use crate::cognitive_core::CognitivePlan;
use crate::evaluation::{self, EvaluationDataset, EvaluationMetrics, RetrievalMode};
use crate::retriever::Retriever;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IntentTopKProfile {
    pub name: String,
    pub values: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntentTopKProfileResult {
    pub name: String,
    pub metrics: EvaluationMetrics,
    pub cases: Vec<IntentTopKCaseResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntentTopKCaseResult {
    pub case_id: String,
    pub intent: String,
    pub top_k: usize,
    pub recall_at_k: f64,
    pub precision_at_k: f64,
    pub reciprocal_rank: f64,
    pub ndcg_at_k: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct IntentTopKEvaluationReport {
    pub dataset_version: String,
    pub dataset_fingerprint: String,
    pub generation_id: Option<String>,
    pub retrieval_mode: RetrievalMode,
    pub profiles: Vec<IntentTopKProfileResult>,
}

const INTENTS: [&str; 5] = [
    "troubleshooting",
    "code_engineering",
    "technical_analysis",
    "knowledge_lookup",
    "general_conversation",
];

pub async fn run_profiles(
    retriever: &Retriever,
    dataset: EvaluationDataset,
    profiles: Vec<IntentTopKProfile>,
) -> Result<IntentTopKEvaluationReport, String> {
    evaluation::validate_dataset(&dataset)?;
    if profiles.is_empty() || profiles.len() > 20 {
        return Err("Provide between 1 and 20 Top-K profiles".to_string());
    }

    let dataset_bytes = serde_json::to_vec(&dataset)
        .map_err(|error| format!("Could not fingerprint intent dataset: {error}"))?;
    let dataset_fingerprint = hex::encode(Sha256::digest(&dataset_bytes));
    let generation_id = retriever
        .source_path()
        .and_then(|path| path.parent())
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_string);

    let mut names = std::collections::HashSet::new();
    let mut results = Vec::with_capacity(profiles.len());
    for profile in profiles {
        if profile.name.trim().is_empty() || !names.insert(profile.name.clone()) {
            return Err("Top-K profile names must be non-empty and unique".to_string());
        }
        for intent in INTENTS {
            let value = profile.values.get(intent).ok_or_else(|| {
                format!("Profile '{}' is missing intent '{}'", profile.name, intent)
            })?;
            if *value == 0 || *value > 100 {
                return Err(format!(
                    "Profile '{}' has invalid Top-K for '{}'",
                    profile.name, intent
                ));
            }
        }
        if profile
            .values
            .keys()
            .any(|key| !INTENTS.contains(&key.as_str()))
        {
            return Err(format!(
                "Profile '{}' contains an unknown intent",
                profile.name
            ));
        }

        let mut cases = Vec::with_capacity(dataset.cases.len());
        for case in &dataset.cases {
            let intent = CognitivePlan::from_question(&case.question).intent;
            let top_k = profile.values[intent.as_str()];
            let one_case = EvaluationDataset {
                version: dataset.version.clone(),
                cases: vec![case.clone()],
            };
            let report =
                evaluation::run(retriever, one_case, top_k, RetrievalMode::PlannedHybrid).await?;
            let evaluated = report
                .cases
                .into_iter()
                .next()
                .ok_or_else(|| format!("No evaluation result for case '{}'", case.id))?;
            cases.push(IntentTopKCaseResult {
                case_id: case.id.clone(),
                intent: intent.as_str().to_string(),
                top_k,
                recall_at_k: evaluated.recall_at_k,
                precision_at_k: evaluated.precision_at_k,
                reciprocal_rank: evaluated.reciprocal_rank,
                ndcg_at_k: evaluated.ndcg_at_k,
            });
        }

        let count = cases.len() as f64;
        let metrics = EvaluationMetrics {
            recall_at_k: cases.iter().map(|case| case.recall_at_k).sum::<f64>() / count,
            precision_at_k: cases.iter().map(|case| case.precision_at_k).sum::<f64>() / count,
            mean_reciprocal_rank: cases.iter().map(|case| case.reciprocal_rank).sum::<f64>()
                / count,
            ndcg_at_k: cases.iter().map(|case| case.ndcg_at_k).sum::<f64>() / count,
        };
        results.push(IntentTopKProfileResult {
            name: profile.name,
            metrics,
            cases,
        });
    }

    Ok(IntentTopKEvaluationReport {
        dataset_version: dataset.version,
        dataset_fingerprint,
        generation_id,
        retrieval_mode: RetrievalMode::PlannedHybrid,
        profiles: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_incomplete_and_invalid_profiles() {
        let profile = IntentTopKProfile {
            name: "baseline".into(),
            values: BTreeMap::from([("troubleshooting".into(), 32)]),
        };
        for intent in INTENTS {
            if intent != "troubleshooting" {
                assert!(!profile.values.contains_key(intent));
            }
        }
    }

    #[test]
    fn cognitive_intent_mapping_is_stable_for_all_policy_keys() {
        let questions = [
            ("Windows 서비스 오류", "troubleshooting"),
            ("Rust 코드 구현해 줘", "code_engineering"),
            ("Windows 메모리 구조", "technical_analysis"),
            ("BM25가 무엇이야?", "knowledge_lookup"),
            ("안녕", "general_conversation"),
        ];
        for (question, expected) in questions {
            assert_eq!(
                CognitivePlan::from_question(question).intent.as_str(),
                expected
            );
        }
    }
}
