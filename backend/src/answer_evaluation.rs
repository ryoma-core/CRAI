use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AnswerEvaluationDataset {
    pub version: String,
    pub cases: Vec<AnswerEvaluationCase>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AnswerEvaluationCase {
    pub id: String,
    pub question: String,
    pub expected_claims: Vec<ExpectedClaim>,
    #[serde(default)]
    pub evidence: Vec<EvaluationEvidence>,
    #[serde(default)]
    pub mutually_exclusive_claim_groups: Vec<Vec<String>>,
    #[serde(default)]
    pub domain_checks: Vec<crate::answer_domain_verifier::DomainCheck>,
    #[serde(default)]
    pub reviewer_gold_claims: Vec<ReviewerGoldClaim>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReviewerGoldClaim {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    pub verdict: ClaimVerdict,
    pub annotator_ids: Vec<String>,
    #[serde(default)]
    pub adjudicated: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EvaluationEvidence {
    pub id: String,
    pub source_path: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExpectedClaim {
    pub id: String,
    pub text: String,
    pub required_sources: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AnswerResponse {
    pub case_id: String,
    #[serde(default)]
    pub model_id: String,
    pub answer: String,
    pub claims: Vec<ObservedClaim>,
    pub citation_sources: Vec<CitationSource>,
    #[serde(default)]
    pub reasoning_steps: Vec<ReasoningStep>,
    #[serde(default)]
    pub claim_reviews: Vec<ClaimReview>,
    #[serde(default)]
    pub completeness_reviews: Vec<CompletenessReview>,
    #[serde(default)]
    pub reasoning_reviews: Vec<ReasoningReview>,
    #[serde(default)]
    pub reviewer_calibration_reviews: Vec<ReviewerCalibrationReview>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClaimVerdict {
    Supported,
    Contradicted,
    InsufficientEvidence,
    Unverifiable,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct VerdictProbabilities {
    pub supported: f64,
    pub contradicted: f64,
    pub insufficient_evidence: f64,
    pub unverifiable: f64,
}

impl VerdictProbabilities {
    fn values(&self) -> [f64; 4] {
        [
            self.supported,
            self.contradicted,
            self.insufficient_evidence,
            self.unverifiable,
        ]
    }
    fn for_verdict(&self, verdict: ClaimVerdict) -> f64 {
        match verdict {
            ClaimVerdict::Supported => self.supported,
            ClaimVerdict::Contradicted => self.contradicted,
            ClaimVerdict::InsufficientEvidence => self.insufficient_evidence,
            ClaimVerdict::Unverifiable => self.unverifiable,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClaimReview {
    pub claim_id: String,
    pub reviewer_model_id: String,
    pub verdict: ClaimVerdict,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CompletenessReview {
    pub criterion_id: String,
    pub reviewer_model_id: String,
    pub covered: bool,
    #[serde(default)]
    pub supporting_claim_ids: Vec<String>,
    #[serde(default)]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReviewerCalibrationReview {
    pub gold_claim_id: String,
    pub reviewer_model_id: String,
    pub verdict: ClaimVerdict,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    pub probabilities: VerdictProbabilities,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewerCalibrationClassMetrics {
    pub verdict: ClaimVerdict,
    pub true_positive: usize,
    pub false_positive: usize,
    pub false_negative: usize,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewerCalibrationBinMetrics {
    pub bin_index: usize,
    pub lower_bound: f64,
    pub upper_bound: f64,
    pub count: usize,
    pub mean_confidence: f64,
    pub accuracy: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReviewerCalibrationMetrics {
    pub label_count: usize,
    pub adjudicated_label_count: usize,
    pub single_annotator_label_count: usize,
    pub gold_standard_status: &'static str,
    pub accuracy: f64,
    pub macro_precision: f64,
    pub macro_recall: f64,
    pub macro_f1: f64,
    pub brier_score: f64,
    pub expected_calibration_error: f64,
    pub reliability_bins: Vec<ReviewerCalibrationBinMetrics>,
    pub per_class: Vec<ReviewerCalibrationClassMetrics>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ObservedClaim {
    #[serde(default)]
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub citation_ids: Vec<String>,
    #[serde(default)]
    pub expected_claim_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReasoningStep {
    pub id: String,
    #[serde(default)]
    pub assertion: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub supports_claim_ids: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReasoningReview {
    pub step_id: String,
    pub reviewer_model_id: String,
    pub verdict: ClaimVerdict,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
    #[serde(default)]
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CitationSource {
    pub id: String,
    pub source_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnswerEvaluationReport {
    pub run_id: String,
    pub created_at_unix: u64,
    pub dataset_version: String,
    pub dataset_fingerprint: String,
    pub evaluation_scope: &'static str,
    pub metrics: AnswerEvaluationMetrics,
    pub cases: Vec<AnswerCaseResult>,
    pub model_comparison: std::collections::BTreeMap<String, ModelQualityMetrics>,
    pub statistical_comparisons: Vec<crate::answer_statistics::PairedMetricComparison>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnswerEvaluationMetrics {
    pub expected_claim_coverage: f64,
    pub citation_source_precision: f64,
    pub citation_id_validity: f64,
    pub unsupported_claim_rate: f64,
    pub completeness: f64,
    pub semantic_completeness_coverage: Option<f64>,
    pub reasoning_review_coverage: Option<f64>,
    pub reasoning_semantic_validity: Option<f64>,
    pub reasoning_consistency_validity: Option<f64>,
    pub reasoning_reviewed_step_count: usize,
    pub domain_check_pass_rate: Option<f64>,
    pub domain_check_passed_count: usize,
    pub domain_check_evaluated_count: usize,
    pub domain_check_unavailable_count: usize,
    pub reviewer_calibration: Option<ReviewerCalibrationMetrics>,
    pub observed_claim_precision: f64,
    pub reasoning_structure_validity: Option<f64>,
    pub contradiction_count: usize,
    pub semantic_review_coverage: Option<f64>,
    pub supported_claim_rate: Option<f64>,
    pub contradicted_claim_rate: Option<f64>,
    pub insufficient_evidence_claim_rate: Option<f64>,
    pub unverifiable_claim_rate: Option<f64>,
    pub semantic_reviewed_claim_count: usize,
    pub semantic_correctness: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelQualityMetrics {
    pub response_count: usize,
    pub expected_claim_coverage: f64,
    pub semantic_completeness_coverage: Option<f64>,
    pub reasoning_review_coverage: Option<f64>,
    pub reasoning_semantic_validity: Option<f64>,
    pub reasoning_consistency_validity: Option<f64>,
    pub reasoning_reviewed_step_count: usize,
    pub domain_check_pass_rate: Option<f64>,
    pub domain_check_passed_count: usize,
    pub domain_check_evaluated_count: usize,
    pub domain_check_unavailable_count: usize,
    pub reviewer_calibration: Option<ReviewerCalibrationMetrics>,
    pub observed_claim_precision: f64,
    pub citation_id_validity: f64,
    pub unsupported_claim_rate: f64,
    pub reasoning_structure_validity: Option<f64>,
    pub reasoning_evaluated_case_count: usize,
    pub semantic_review_coverage: Option<f64>,
    pub supported_claim_rate: Option<f64>,
    pub contradicted_claim_rate: Option<f64>,
    pub insufficient_evidence_claim_rate: Option<f64>,
    pub unverifiable_claim_rate: Option<f64>,
    pub semantic_reviewed_claim_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct AnswerCaseResult {
    pub case_id: String,
    pub model_id: String,
    pub expected_claim_count: usize,
    pub observed_claim_count: usize,
    pub matched_expected_claims: usize,
    pub expected_claim_coverage: f64,
    pub semantic_completeness_coverage: Option<f64>,
    pub reasoning_review_coverage: Option<f64>,
    pub reasoning_semantic_validity: Option<f64>,
    pub reasoning_consistency_validity: Option<f64>,
    pub reasoning_dependency_violations: Vec<String>,
    pub reasoning_reviewed_step_count: usize,
    pub domain_check_pass_rate: Option<f64>,
    pub domain_check_passed_count: usize,
    pub domain_check_evaluated_count: usize,
    pub domain_check_unavailable_count: usize,
    pub domain_check_results: Vec<crate::answer_domain_verifier::DomainCheckResult>,
    pub reviewer_calibration: Option<ReviewerCalibrationMetrics>,
    pub citation_source_precision: f64,
    pub citation_id_validity: f64,
    pub unsupported_claim_rate: f64,
    pub observed_claim_precision: f64,
    pub reasoning_step_count: usize,
    pub invalid_reasoning_dependencies: Vec<String>,
    pub reasoning_cycle: bool,
    pub contradiction_count: usize,
    pub semantic_review_coverage: Option<f64>,
    pub supported_claim_rate: Option<f64>,
    pub contradicted_claim_rate: Option<f64>,
    pub insufficient_evidence_claim_rate: Option<f64>,
    pub unverifiable_claim_rate: Option<f64>,
    pub semantic_reviewed_claim_count: usize,
    pub supported_claim_count: usize,
    pub contradicted_claim_count: usize,
    pub insufficient_evidence_claim_count: usize,
    pub unverifiable_claim_count: usize,
    pub semantic_reviewer_ids: Vec<String>,
    pub invalid_citation_ids: Vec<String>,
    pub unmatched_claims: Vec<String>,
}

const CLAIM_MATCH_THRESHOLD: f64 = 0.35;

pub fn evaluate(
    dataset: AnswerEvaluationDataset,
    responses: Vec<AnswerResponse>,
) -> Result<AnswerEvaluationReport, String> {
    validate_dataset(&dataset)?;
    let fingerprint_bytes = serde_json::to_vec(&dataset)
        .map_err(|error| format!("Could not fingerprint answer dataset: {error}"))?;
    let dataset_fingerprint = hex::encode(Sha256::digest(&fingerprint_bytes));

    let expected_ids = dataset
        .cases
        .iter()
        .map(|case| case.id.as_str())
        .collect::<HashSet<_>>();
    let mut response_by_model_case = HashMap::new();
    let mut model_ids = HashSet::new();
    for response in responses {
        let model_id = if response.model_id.trim().is_empty() {
            "unspecified".to_string()
        } else {
            response.model_id.trim().to_string()
        };
        if !expected_ids.contains(response.case_id.as_str()) {
            return Err("Response contains a case_id not present in the dataset".to_string());
        }
        let key = (model_id.clone(), response.case_id.clone());
        if response_by_model_case.insert(key, response).is_some() {
            return Err("Duplicate response for the same model_id and case_id".to_string());
        }
        model_ids.insert(model_id);
    }
    if model_ids.is_empty() {
        return Err("At least one model response is required".to_string());
    }
    let mut model_ids = model_ids.into_iter().collect::<Vec<_>>();
    model_ids.sort();

    let mut cases = Vec::with_capacity(dataset.cases.len() * model_ids.len());
    for model_id in &model_ids {
        for case in &dataset.cases {
            let response = response_by_model_case
                .get(&(model_id.clone(), case.id.clone()))
                .ok_or_else(|| {
                    format!(
                        "Missing response for model {} and case {}",
                        model_id, case.id
                    )
                })?;
            cases.push(evaluate_case(case, response, model_id)?);
        }
    }

    let mut model_cases: HashMap<String, Vec<&AnswerCaseResult>> = HashMap::new();
    for case in &cases {
        model_cases
            .entry(case.model_id.clone())
            .or_default()
            .push(case);
    }
    let model_comparison = model_cases
        .into_iter()
        .map(|(model_id, model_results)| {
            let n = model_results.len() as f64;
            let avg = |f: fn(&AnswerCaseResult) -> f64| {
                model_results.iter().map(|case| f(case)).sum::<f64>() / n
            };
            let reasoning_cases = model_results
                .iter()
                .copied()
                .filter(|case| case.reasoning_step_count > 0)
                .collect::<Vec<_>>();
            let reasoning_structure_validity = if reasoning_cases.is_empty() {
                None
            } else {
                Some(
                    reasoning_cases
                        .iter()
                        .filter(|case| {
                            case.invalid_reasoning_dependencies.is_empty() && !case.reasoning_cycle
                        })
                        .count() as f64
                        / reasoning_cases.len() as f64,
                )
            };
            (
                model_id,
                ModelQualityMetrics {
                    response_count: model_results.len(),
                    expected_claim_coverage: avg(|case| case.expected_claim_coverage),
                    semantic_completeness_coverage: mean_optional(
                        model_results
                            .iter()
                            .map(|case| case.semantic_completeness_coverage),
                    ),
                    reasoning_review_coverage: mean_present(
                        model_results
                            .iter()
                            .map(|case| case.reasoning_review_coverage),
                    ),
                    reasoning_semantic_validity: mean_present(
                        model_results
                            .iter()
                            .map(|case| case.reasoning_semantic_validity),
                    ),
                    reasoning_consistency_validity: mean_present(
                        model_results
                            .iter()
                            .map(|case| case.reasoning_consistency_validity),
                    ),
                    reasoning_reviewed_step_count: model_results
                        .iter()
                        .map(|case| case.reasoning_reviewed_step_count)
                        .sum(),
                    domain_check_pass_rate: {
                        let evaluated = model_results
                            .iter()
                            .map(|case| case.domain_check_evaluated_count)
                            .sum::<usize>();
                        if evaluated == 0 {
                            None
                        } else {
                            Some(
                                model_results
                                    .iter()
                                    .map(|case| case.domain_check_passed_count)
                                    .sum::<usize>() as f64
                                    / evaluated as f64,
                            )
                        }
                    },
                    domain_check_passed_count: model_results
                        .iter()
                        .map(|case| case.domain_check_passed_count)
                        .sum(),
                    domain_check_evaluated_count: model_results
                        .iter()
                        .map(|case| case.domain_check_evaluated_count)
                        .sum(),
                    domain_check_unavailable_count: model_results
                        .iter()
                        .map(|case| case.domain_check_unavailable_count)
                        .sum(),
                    reviewer_calibration: combine_reviewer_calibration(
                        model_results
                            .iter()
                            .filter_map(|case| case.reviewer_calibration.as_ref()),
                    ),
                    observed_claim_precision: avg(|case| case.observed_claim_precision),
                    citation_id_validity: avg(|case| case.citation_id_validity),
                    unsupported_claim_rate: avg(|case| case.unsupported_claim_rate),
                    reasoning_structure_validity,
                    reasoning_evaluated_case_count: reasoning_cases.len(),
                    semantic_review_coverage: semantic_review_coverage(
                        model_results.iter().copied(),
                    ),
                    supported_claim_rate: semantic_rate(
                        model_results
                            .iter()
                            .map(|case| case.supported_claim_count)
                            .sum(),
                        model_results
                            .iter()
                            .map(|case| case.semantic_reviewed_claim_count)
                            .sum(),
                    ),
                    contradicted_claim_rate: semantic_rate(
                        model_results
                            .iter()
                            .map(|case| case.contradicted_claim_count)
                            .sum(),
                        model_results
                            .iter()
                            .map(|case| case.semantic_reviewed_claim_count)
                            .sum(),
                    ),
                    insufficient_evidence_claim_rate: semantic_rate(
                        model_results
                            .iter()
                            .map(|case| case.insufficient_evidence_claim_count)
                            .sum(),
                        model_results
                            .iter()
                            .map(|case| case.semantic_reviewed_claim_count)
                            .sum(),
                    ),
                    unverifiable_claim_rate: semantic_rate(
                        model_results
                            .iter()
                            .map(|case| case.unverifiable_claim_count)
                            .sum(),
                        model_results
                            .iter()
                            .map(|case| case.semantic_reviewed_claim_count)
                            .sum(),
                    ),
                    semantic_reviewed_claim_count: model_results
                        .iter()
                        .map(|case| case.semantic_reviewed_claim_count)
                        .sum(),
                },
            )
        })
        .collect();

    let count = cases.len() as f64;
    let expected_claim_coverage = cases
        .iter()
        .map(|case| case.expected_claim_coverage)
        .sum::<f64>()
        / count;
    let semantic_completeness_coverage =
        mean_optional(cases.iter().map(|case| case.semantic_completeness_coverage));
    let reasoning_review_coverage =
        mean_present(cases.iter().map(|case| case.reasoning_review_coverage));
    let reasoning_semantic_validity =
        mean_present(cases.iter().map(|case| case.reasoning_semantic_validity));
    let reasoning_consistency_validity =
        mean_present(cases.iter().map(|case| case.reasoning_consistency_validity));
    let reasoning_reviewed_step_count = cases
        .iter()
        .map(|case| case.reasoning_reviewed_step_count)
        .sum();
    let domain_check_passed_count = cases
        .iter()
        .map(|case| case.domain_check_passed_count)
        .sum::<usize>();
    let domain_check_evaluated_count = cases
        .iter()
        .map(|case| case.domain_check_evaluated_count)
        .sum::<usize>();
    let domain_check_pass_rate = if domain_check_evaluated_count == 0 {
        None
    } else {
        Some(domain_check_passed_count as f64 / domain_check_evaluated_count as f64)
    };
    let domain_check_unavailable_count = cases
        .iter()
        .map(|case| case.domain_check_unavailable_count)
        .sum();
    let reviewer_calibration = combine_reviewer_calibration(
        cases
            .iter()
            .filter_map(|case| case.reviewer_calibration.as_ref()),
    );
    let citation_source_precision =
        mean_non_empty(cases.iter().map(|case| case.citation_source_precision));
    let citation_id_validity = mean_non_empty(cases.iter().map(|case| case.citation_id_validity));
    let unsupported_claim_rate =
        mean_non_empty(cases.iter().map(|case| case.unsupported_claim_rate));
    let observed_claim_precision =
        mean_non_empty(cases.iter().map(|case| case.observed_claim_precision));
    let reasoning_cases = cases
        .iter()
        .filter(|case| case.reasoning_step_count > 0)
        .collect::<Vec<_>>();
    let reasoning_structure_validity = if reasoning_cases.is_empty() {
        None
    } else {
        Some(
            reasoning_cases
                .iter()
                .filter(|case| {
                    case.invalid_reasoning_dependencies.is_empty() && !case.reasoning_cycle
                })
                .count() as f64
                / reasoning_cases.len() as f64,
        )
    };
    let contradiction_count = cases.iter().map(|case| case.contradiction_count).sum();
    let semantic_reviewed_claim_count = cases
        .iter()
        .map(|case| case.semantic_reviewed_claim_count)
        .sum::<usize>();
    let semantic_review_coverage = semantic_coverage(
        cases.iter().map(|case| case.observed_claim_count).sum(),
        semantic_reviewed_claim_count,
    );
    let supported_claim_rate = semantic_rate(
        cases.iter().map(|case| case.supported_claim_count).sum(),
        semantic_reviewed_claim_count,
    );
    let contradicted_claim_rate = semantic_rate(
        cases.iter().map(|case| case.contradicted_claim_count).sum(),
        semantic_reviewed_claim_count,
    );
    let insufficient_evidence_claim_rate = semantic_rate(
        cases
            .iter()
            .map(|case| case.insufficient_evidence_claim_count)
            .sum(),
        semantic_reviewed_claim_count,
    );
    let unverifiable_claim_rate = semantic_rate(
        cases.iter().map(|case| case.unverifiable_claim_count).sum(),
        semantic_reviewed_claim_count,
    );

    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_secs();

    let statistical_comparisons = crate::answer_statistics::compare(&cases, &dataset_fingerprint);

    Ok(AnswerEvaluationReport {
        run_id: Uuid::new_v4().to_string(),
        created_at_unix,
        dataset_version: dataset.version,
        dataset_fingerprint,
        evaluation_scope: "claim_citation_semantic_completeness_reasoning_dependency_consistency_deterministic_domain_checks_human_gold_reviewer_calibration_and_paired_statistical_comparison",
        metrics: AnswerEvaluationMetrics {
            expected_claim_coverage,
            citation_source_precision,
            citation_id_validity,
            unsupported_claim_rate,
            completeness: semantic_completeness_coverage.unwrap_or(expected_claim_coverage),
            semantic_completeness_coverage,
            reasoning_review_coverage,
            reasoning_semantic_validity,
            reasoning_consistency_validity,
            reasoning_reviewed_step_count,
            domain_check_pass_rate,
            domain_check_passed_count,
            domain_check_evaluated_count,
            domain_check_unavailable_count,
            reviewer_calibration,
            observed_claim_precision,
            reasoning_structure_validity,
            contradiction_count,
            semantic_review_coverage,
            supported_claim_rate,
            contradicted_claim_rate,
            insufficient_evidence_claim_rate,
            unverifiable_claim_rate,
            semantic_reviewed_claim_count,
            semantic_correctness: if semantic_reviewed_claim_count > 0 {
                "externally_supplied_independent_review_recorded_not_intrinsically_verified"
            } else {
                "not_evaluated_requires_human_review_or_independent_judge"
            },
        },
        cases,
        model_comparison,
        statistical_comparisons,
    })
}

fn evaluate_case(
    expected: &AnswerEvaluationCase,
    response: &AnswerResponse,
    model_id: &str,
) -> Result<AnswerCaseResult, String> {
    let citation_map = response
        .citation_sources
        .iter()
        .map(|source| (source.id.as_str(), source.source_path.as_str()))
        .collect::<HashMap<_, _>>();
    if citation_map.len() != response.citation_sources.len() {
        return Err(format!(
            "Case {} contains duplicate citation source IDs",
            expected.id
        ));
    }

    let mut invalid_citation_ids = Vec::new();
    let mut valid_citation_count = 0usize;
    let mut total_citation_count = 0usize;
    let mut supported_citation_count = 0usize;
    let mut matched_expected = HashSet::new();
    let mut unmatched_claims = Vec::new();
    let mut unsupported_claim_count = 0usize;
    let expected_by_id = expected
        .expected_claims
        .iter()
        .map(|claim| (claim.id.as_str(), claim))
        .collect::<HashMap<_, _>>();
    let mut matched_observed = HashSet::new();
    let mut asserted_expected_ids = HashSet::new();

    for claim in &response.claims {
        let cited_sources = claim
            .citation_ids
            .iter()
            .filter_map(|id| {
                total_citation_count += 1;
                match citation_map.get(id.as_str()) {
                    Some(path) => {
                        valid_citation_count += 1;
                        Some(normalize(path))
                    }
                    None => {
                        invalid_citation_ids.push(id.clone());
                        None
                    }
                }
            })
            .collect::<Vec<_>>();

        let best = if let Some(claim_id) = claim.expected_claim_id.as_deref() {
            expected_by_id
                .get(claim_id)
                .map(|reference| (claim_id, *reference))
        } else {
            expected
                .expected_claims
                .iter()
                .map(|reference| (reference.id.as_str(), reference))
                .max_by(|left, right| {
                    lexical_similarity(&claim.text, &left.1.text)
                        .total_cmp(&lexical_similarity(&claim.text, &right.1.text))
                })
                .filter(|(_, reference)| {
                    lexical_similarity(&claim.text, &reference.text) >= CLAIM_MATCH_THRESHOLD
                })
        };

        let matched = best;
        if let Some((claim_id, reference)) = matched {
            if !matched_observed.insert(claim_id.to_string()) {
                unsupported_claim_count += 1;
                unmatched_claims.push(claim.text.clone());
                continue;
            }
            // The harness may deliberately withhold expected IDs from the model.
            // A deterministic claim match still means the response asserted it.
            asserted_expected_ids.insert(claim_id.to_string());
            let index = expected
                .expected_claims
                .iter()
                .position(|item| item.id == claim_id)
                .unwrap();
            matched_expected.insert(index);
            let required = reference
                .required_sources
                .iter()
                .map(|path| normalize(path))
                .collect::<HashSet<_>>();
            let supported_for_claim = cited_sources
                .iter()
                .filter(|source| required.contains(*source))
                .count();
            supported_citation_count += supported_for_claim;
            if supported_for_claim == 0 {
                unsupported_claim_count += 1;
                unmatched_claims.push(claim.text.clone());
            }
        } else {
            unsupported_claim_count += 1;
            unmatched_claims.push(claim.text.clone());
        }
    }

    let expected_count = expected.expected_claims.len();
    let observed_count = response.claims.len();
    let expected_claim_coverage = matched_expected.len() as f64 / expected_count as f64;
    let citation_source_precision = if total_citation_count == 0 {
        0.0
    } else {
        supported_citation_count as f64 / total_citation_count as f64
    };
    let citation_id_validity = if total_citation_count == 0 {
        0.0
    } else {
        valid_citation_count as f64 / total_citation_count as f64
    };
    let unsupported_claim_rate = if observed_count == 0 {
        0.0
    } else {
        unsupported_claim_count as f64 / observed_count as f64
    };
    let observed_claim_precision = if observed_count == 0 {
        0.0
    } else {
        matched_observed.len() as f64 / observed_count as f64
    };
    let observed_claim_ids = response
        .claims
        .iter()
        .enumerate()
        .map(|(index, claim)| {
            if claim.id.trim().is_empty() {
                format!("observed-{}", index + 1)
            } else {
                claim.id.trim().to_string()
            }
        })
        .collect::<HashSet<_>>();
    let (invalid_reasoning_dependencies, reasoning_cycle) = validate_reasoning_graph(
        &response.reasoning_steps,
        &expected_by_id,
        &observed_claim_ids,
    );
    let (reasoning_review_coverage, reasoning_semantic_validity, reasoning_reviewed_step_count) =
        evaluate_reasoning_reviews(expected, response, model_id)?;
    let reasoning_dependency_violations = validate_reasoning_verdict_propagation(
        &response.reasoning_steps,
        &response.reasoning_reviews,
    );
    let reasoning_consistency_validity = if response.reasoning_steps.is_empty() {
        None
    } else {
        Some(
            if !response.reasoning_reviews.is_empty() && reasoning_dependency_violations.is_empty()
            {
                1.0
            } else {
                0.0
            },
        )
    };
    let domain_check_results =
        crate::answer_domain_verifier::evaluate(&expected.domain_checks, &response.answer)?;
    let domain_check_unavailable_count = domain_check_results
        .iter()
        .filter(|item| item.status == "unavailable")
        .count();
    let domain_check_evaluated = domain_check_results
        .iter()
        .filter(|item| matches!(item.status.as_str(), "passed" | "failed" | "timeout"))
        .collect::<Vec<_>>();
    let domain_check_passed_count = domain_check_evaluated
        .iter()
        .filter(|item| item.status == "passed")
        .count();
    let domain_check_evaluated_count = domain_check_evaluated.len();
    let domain_check_pass_rate = if domain_check_evaluated_count == 0 {
        None
    } else {
        Some(domain_check_passed_count as f64 / domain_check_evaluated_count as f64)
    };
    let reviewer_calibration =
        evaluate_reviewer_calibration(expected, response, model_id, &citation_map)?;
    let contradiction_count = expected
        .mutually_exclusive_claim_groups
        .iter()
        .filter(|group| {
            group
                .iter()
                .filter(|id| asserted_expected_ids.contains(*id))
                .count()
                > 1
        })
        .count();
    let mut reviewed_claim_ids = HashSet::new();
    let mut reviewer_ids = HashSet::new();
    let mut supported_reviews = 0usize;
    let mut contradicted_reviews = 0usize;
    let mut insufficient_reviews = 0usize;
    let mut unverifiable_reviews = 0usize;
    for review in &response.claim_reviews {
        if review.reviewer_model_id.trim().is_empty()
            || review.reviewer_model_id.trim() == model_id
            || !(observed_claim_ids.contains(review.claim_id.as_str())
                || (expected_by_id.contains_key(review.claim_id.as_str())
                    && asserted_expected_ids.contains(&review.claim_id)))
            || !reviewed_claim_ids.insert(review.claim_id.as_str())
        {
            return Err(format!(
                "Case {} has an invalid or non-independent semantic review",
                expected.id
            ));
        }
        if matches!(
            review.verdict,
            ClaimVerdict::Supported | ClaimVerdict::Contradicted
        ) && review.evidence_ids.is_empty()
        {
            return Err(format!(
                "Case {} semantic verdict requires evidence IDs",
                expected.id
            ));
        }
        for evidence_id in &review.evidence_ids {
            if !citation_map.contains_key(evidence_id.as_str()) {
                return Err(format!(
                    "Case {} review references unknown evidence ID {}",
                    expected.id, evidence_id
                ));
            }
        }
        reviewer_ids.insert(review.reviewer_model_id.trim().to_string());
        match review.verdict {
            ClaimVerdict::Supported => supported_reviews += 1,
            ClaimVerdict::Contradicted => contradicted_reviews += 1,
            ClaimVerdict::InsufficientEvidence => insufficient_reviews += 1,
            ClaimVerdict::Unverifiable => unverifiable_reviews += 1,
        }
    }
    let semantic_reviewed_claim_count = response.claim_reviews.len();
    let semantic_review_coverage = if observed_count == 0 {
        None
    } else {
        Some(semantic_reviewed_claim_count as f64 / observed_count as f64)
    };
    let semantic_rate = |count: usize| {
        if semantic_reviewed_claim_count == 0 {
            None
        } else {
            Some(count as f64 / semantic_reviewed_claim_count as f64)
        }
    };

    Ok(AnswerCaseResult {
        case_id: expected.id.clone(),
        model_id: model_id.to_string(),
        expected_claim_count: expected_count,
        observed_claim_count: observed_count,
        matched_expected_claims: matched_expected.len(),
        expected_claim_coverage,
        semantic_completeness_coverage: evaluate_completeness_reviews(
            expected,
            response,
            &observed_claim_ids,
            model_id,
        )?,
        reasoning_review_coverage,
        reasoning_semantic_validity,
        reasoning_consistency_validity,
        reasoning_dependency_violations,
        reasoning_reviewed_step_count,
        domain_check_pass_rate,
        domain_check_passed_count,
        domain_check_evaluated_count,
        domain_check_unavailable_count,
        domain_check_results,
        reviewer_calibration,
        citation_source_precision,
        citation_id_validity,
        unsupported_claim_rate,
        observed_claim_precision,
        reasoning_step_count: response.reasoning_steps.len(),
        invalid_reasoning_dependencies,
        reasoning_cycle,
        contradiction_count,
        semantic_review_coverage,
        supported_claim_rate: semantic_rate(supported_reviews),
        contradicted_claim_rate: semantic_rate(contradicted_reviews),
        insufficient_evidence_claim_rate: semantic_rate(insufficient_reviews),
        unverifiable_claim_rate: semantic_rate(unverifiable_reviews),
        semantic_reviewed_claim_count,
        supported_claim_count: supported_reviews,
        contradicted_claim_count: contradicted_reviews,
        insufficient_evidence_claim_count: insufficient_reviews,
        unverifiable_claim_count: unverifiable_reviews,
        semantic_reviewer_ids: {
            let mut ids = reviewer_ids.into_iter().collect::<Vec<_>>();
            ids.sort();
            ids
        },
        invalid_citation_ids,
        unmatched_claims,
    })
}

fn calibration_bins(
    values: impl Iterator<Item = (f64, bool)>,
) -> (Vec<ReviewerCalibrationBinMetrics>, f64) {
    let mut counts = [0usize; 10];
    let mut confidence_sums = [0.0f64; 10];
    let mut correct_counts = [0usize; 10];
    let mut total = 0usize;
    for (confidence, correct) in values {
        let index = ((confidence.clamp(0.0, 1.0) * 10.0).floor() as usize).min(9);
        counts[index] += 1;
        confidence_sums[index] += confidence;
        if correct {
            correct_counts[index] += 1;
        }
        total += 1;
    }
    let mut bins = Vec::new();
    let mut ece = 0.0;
    for index in 0..10 {
        if counts[index] == 0 {
            continue;
        }
        let mean_confidence = confidence_sums[index] / counts[index] as f64;
        let accuracy = correct_counts[index] as f64 / counts[index] as f64;
        ece += (counts[index] as f64 / total as f64) * (accuracy - mean_confidence).abs();
        bins.push(ReviewerCalibrationBinMetrics {
            bin_index: index,
            lower_bound: index as f64 / 10.0,
            upper_bound: (index + 1) as f64 / 10.0,
            count: counts[index],
            mean_confidence,
            accuracy,
        });
    }
    (bins, ece)
}

fn combine_reviewer_calibration<'a>(
    values: impl Iterator<Item = &'a ReviewerCalibrationMetrics>,
) -> Option<ReviewerCalibrationMetrics> {
    let values = values.collect::<Vec<_>>();
    if values.is_empty() {
        return None;
    }
    let classes = [
        ClaimVerdict::Supported,
        ClaimVerdict::Contradicted,
        ClaimVerdict::InsufficientEvidence,
        ClaimVerdict::Unverifiable,
    ];
    let label_count = values.iter().map(|item| item.label_count).sum::<usize>();
    let adjudicated_label_count = values
        .iter()
        .map(|item| item.adjudicated_label_count)
        .sum::<usize>();
    let single_annotator_label_count = values
        .iter()
        .map(|item| item.single_annotator_label_count)
        .sum::<usize>();
    if label_count == 0 {
        return None;
    }
    let accuracy = values
        .iter()
        .map(|item| item.accuracy * item.label_count as f64)
        .sum::<f64>()
        / label_count as f64;
    let brier_score = values
        .iter()
        .map(|item| item.brier_score * item.label_count as f64)
        .sum::<f64>()
        / label_count as f64;
    let mut bin_counts = [0usize; 10];
    let mut bin_confidence = [0.0f64; 10];
    let mut bin_correct = [0usize; 10];
    for value in &values {
        for bin in &value.reliability_bins {
            bin_counts[bin.bin_index] += bin.count;
            bin_confidence[bin.bin_index] += bin.mean_confidence * bin.count as f64;
            bin_correct[bin.bin_index] += (bin.accuracy * bin.count as f64).round() as usize;
        }
    }
    let mut reliability_bins = Vec::new();
    let mut expected_calibration_error = 0.0;
    for index in 0..10 {
        if bin_counts[index] == 0 {
            continue;
        }
        let mean_confidence = bin_confidence[index] / bin_counts[index] as f64;
        let accuracy = bin_correct[index] as f64 / bin_counts[index] as f64;
        expected_calibration_error +=
            (bin_counts[index] as f64 / label_count as f64) * (accuracy - mean_confidence).abs();
        reliability_bins.push(ReviewerCalibrationBinMetrics {
            bin_index: index,
            lower_bound: index as f64 / 10.0,
            upper_bound: (index + 1) as f64 / 10.0,
            count: bin_counts[index],
            mean_confidence,
            accuracy,
        });
    }
    let mut per_class = Vec::new();
    for verdict in classes {
        let mut tp = 0usize;
        let mut fp = 0usize;
        let mut fn_ = 0usize;
        for value in &values {
            if let Some(item) = value.per_class.iter().find(|item| item.verdict == verdict) {
                tp += item.true_positive;
                fp += item.false_positive;
                fn_ += item.false_negative;
            }
        }
        let precision = if tp + fp == 0 {
            0.0
        } else {
            tp as f64 / (tp + fp) as f64
        };
        let recall = if tp + fn_ == 0 {
            0.0
        } else {
            tp as f64 / (tp + fn_) as f64
        };
        let f1 = if precision + recall == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / (precision + recall)
        };
        per_class.push(ReviewerCalibrationClassMetrics {
            verdict,
            true_positive: tp,
            false_positive: fp,
            false_negative: fn_,
            precision,
            recall,
            f1,
        });
    }
    let supported_classes = per_class
        .iter()
        .filter(|item| item.true_positive + item.false_negative > 0)
        .collect::<Vec<_>>();
    let macro_precision = supported_classes
        .iter()
        .map(|item| item.precision)
        .sum::<f64>()
        / supported_classes.len() as f64;
    let macro_recall = supported_classes
        .iter()
        .map(|item| item.recall)
        .sum::<f64>()
        / supported_classes.len() as f64;
    let macro_f1 =
        supported_classes.iter().map(|item| item.f1).sum::<f64>() / supported_classes.len() as f64;
    Some(ReviewerCalibrationMetrics {
        label_count,
        adjudicated_label_count,
        single_annotator_label_count,
        gold_standard_status: if single_annotator_label_count == 0 {
            "fully_adjudicated_multi_annotator"
        } else {
            "contains_single_annotator_reference_labels"
        },
        accuracy,
        macro_precision,
        macro_recall,
        macro_f1,
        brier_score,
        expected_calibration_error,
        reliability_bins,
        per_class,
    })
}

fn evaluate_reviewer_calibration(
    expected: &AnswerEvaluationCase,
    response: &AnswerResponse,
    answer_model_id: &str,
    citation_map: &HashMap<&str, &str>,
) -> Result<Option<ReviewerCalibrationMetrics>, String> {
    if expected.reviewer_gold_claims.is_empty() {
        if !response.reviewer_calibration_reviews.is_empty() {
            return Err(format!(
                "Case {} has reviewer calibration output without human gold labels",
                expected.id
            ));
        }
        return Ok(None);
    }
    let mut gold = HashMap::new();
    let mut adjudicated_label_count = 0usize;
    let mut single_annotator_label_count = 0usize;
    for label in &expected.reviewer_gold_claims {
        if label.id.trim().is_empty()
            || label.text.trim().is_empty()
            || gold.insert(label.id.as_str(), label).is_some()
            || label.evidence_ids.is_empty()
            || label
                .evidence_ids
                .iter()
                .any(|id| !citation_map.contains_key(id.as_str()))
            || label.annotator_ids.is_empty()
            || label.annotator_ids.iter().any(|id| id.trim().is_empty())
            || label.annotator_ids.iter().collect::<HashSet<_>>().len() != label.annotator_ids.len()
            || (label.adjudicated && label.annotator_ids.len() < 2)
            || (!label.adjudicated && label.annotator_ids.len() != 1)
        {
            return Err(format!(
                "Case {} has invalid human reviewer gold label {}",
                expected.id, label.id
            ));
        }
        if label.adjudicated {
            adjudicated_label_count += 1;
        } else {
            single_annotator_label_count += 1;
        }
    }
    let mut predictions = HashMap::new();
    for review in &response.reviewer_calibration_reviews {
        if review.reviewer_model_id.trim().is_empty()
            || review.reviewer_model_id.trim() == answer_model_id
            || !gold.contains_key(review.gold_claim_id.as_str())
            || predictions
                .insert(review.gold_claim_id.as_str(), review)
                .is_some()
        {
            return Err(format!(
                "Case {} has invalid or non-independent reviewer calibration output",
                expected.id
            ));
        }
        let label = gold[review.gold_claim_id.as_str()];
        let probabilities = review.probabilities.values();
        let probability_sum = probabilities.iter().sum::<f64>();
        if probabilities
            .iter()
            .any(|value| !value.is_finite() || !(0.0..=1.0).contains(value))
            || (probability_sum - 1.0).abs() > 0.001
            || review.probabilities.for_verdict(review.verdict) + 1e-9
                < probabilities.iter().copied().fold(0.0, f64::max)
        {
            return Err(format!(
                "Case {} reviewer returned invalid or non-normalized probabilities for {}",
                expected.id, label.id
            ));
        }
        let unique = review.evidence_ids.iter().collect::<HashSet<_>>();
        if unique.len() != review.evidence_ids.len()
            || review.evidence_ids.iter().any(|id| {
                !label.evidence_ids.contains(id) || !citation_map.contains_key(id.as_str())
            })
            || (matches!(
                review.verdict,
                ClaimVerdict::Supported | ClaimVerdict::Contradicted
            ) && review.evidence_ids.is_empty())
        {
            return Err(format!(
                "Case {} reviewer calibration cited evidence outside gold claim {}",
                expected.id, label.id
            ));
        }
    }
    if predictions.len() != gold.len() {
        return Err(format!(
            "Case {} reviewer calibrated {} of {} human-labelled claims",
            expected.id,
            predictions.len(),
            gold.len()
        ));
    }
    let classes = [
        ClaimVerdict::Supported,
        ClaimVerdict::Contradicted,
        ClaimVerdict::InsufficientEvidence,
        ClaimVerdict::Unverifiable,
    ];
    let mut brier_total = 0.0f64;
    let mut confidence_observations = Vec::new();
    for (id, actual) in &gold {
        let review = predictions
            .get(id)
            .ok_or_else(|| format!("Missing reviewer prediction for {id}"))?;
        let probabilities = review.probabilities.values();
        let actual_index = match actual.verdict {
            ClaimVerdict::Supported => 0,
            ClaimVerdict::Contradicted => 1,
            ClaimVerdict::InsufficientEvidence => 2,
            ClaimVerdict::Unverifiable => 3,
        };
        brier_total += probabilities
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let target = if index == actual_index { 1.0 } else { 0.0 };
                (value - target).powi(2)
            })
            .sum::<f64>()
            / 2.0;
        let confidence = probabilities.iter().copied().fold(0.0, f64::max);
        confidence_observations.push((confidence, review.verdict == actual.verdict));
    }
    let brier_score = brier_total / gold.len() as f64;
    let (reliability_bins, expected_calibration_error) =
        calibration_bins(confidence_observations.into_iter());
    let mut per_class = Vec::new();
    for class in classes {
        let mut tp = 0usize;
        let mut fp = 0usize;
        let mut fn_ = 0usize;
        for (id, actual) in &gold {
            let predicted = predictions
                .get(id)
                .ok_or_else(|| format!("Missing reviewer prediction for {id}"))?
                .verdict;
            if actual.verdict == class && predicted == class {
                tp += 1;
            } else if actual.verdict != class && predicted == class {
                fp += 1;
            } else if actual.verdict == class && predicted != class {
                fn_ += 1;
            }
        }
        let precision = if tp + fp == 0 {
            0.0
        } else {
            tp as f64 / (tp + fp) as f64
        };
        let recall = if tp + fn_ == 0 {
            0.0
        } else {
            tp as f64 / (tp + fn_) as f64
        };
        let f1 = if precision + recall == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / (precision + recall)
        };
        per_class.push(ReviewerCalibrationClassMetrics {
            verdict: class,
            true_positive: tp,
            false_positive: fp,
            false_negative: fn_,
            precision,
            recall,
            f1,
        });
    }
    let accuracy = gold
        .iter()
        .filter(|(id, actual)| {
            predictions
                .get(*id)
                .is_some_and(|review| review.verdict == actual.verdict)
        })
        .count() as f64
        / gold.len() as f64;
    let supported_classes = per_class
        .iter()
        .filter(|item| item.true_positive + item.false_negative > 0)
        .collect::<Vec<_>>();
    let count = supported_classes.len() as f64;
    Ok(Some(ReviewerCalibrationMetrics {
        label_count: gold.len(),
        adjudicated_label_count,
        single_annotator_label_count,
        gold_standard_status: if single_annotator_label_count == 0 {
            "fully_adjudicated_multi_annotator"
        } else {
            "contains_single_annotator_reference_labels"
        },
        accuracy,
        brier_score,
        expected_calibration_error,
        reliability_bins,
        macro_precision: supported_classes
            .iter()
            .map(|item| item.precision)
            .sum::<f64>()
            / count,
        macro_recall: supported_classes
            .iter()
            .map(|item| item.recall)
            .sum::<f64>()
            / count,
        macro_f1: supported_classes.iter().map(|item| item.f1).sum::<f64>() / count,
        per_class,
    }))
}

fn evaluate_completeness_reviews(
    expected: &AnswerEvaluationCase,
    response: &AnswerResponse,
    observed_claim_ids: &HashSet<String>,
    answer_model_id: &str,
) -> Result<Option<f64>, String> {
    if response.completeness_reviews.is_empty() {
        return Ok(None);
    }
    let mut seen = HashSet::new();
    let mut covered = 0usize;
    for review in &response.completeness_reviews {
        if review.reviewer_model_id.trim().is_empty()
            || review.reviewer_model_id.trim() == answer_model_id
            || !expected
                .expected_claims
                .iter()
                .any(|item| item.id == review.criterion_id)
            || !seen.insert(review.criterion_id.as_str())
        {
            return Err(format!(
                "Case {} has an invalid or non-independent completeness review",
                expected.id
            ));
        }
        let unique = review.supporting_claim_ids.iter().collect::<HashSet<_>>();
        if unique.len() != review.supporting_claim_ids.len()
            || review
                .supporting_claim_ids
                .iter()
                .any(|id| !observed_claim_ids.contains(id))
            || (review.covered && review.supporting_claim_ids.is_empty())
            || (!review.covered && !review.supporting_claim_ids.is_empty())
        {
            return Err(format!(
                "Case {} has invalid completeness evidence for criterion {}",
                expected.id, review.criterion_id
            ));
        }
        if review.covered {
            covered += 1;
        }
    }
    if seen.len() != expected.expected_claims.len() {
        return Err(format!(
            "Case {} completeness reviewer covered {} of {} required criteria",
            expected.id,
            seen.len(),
            expected.expected_claims.len()
        ));
    }
    Ok(Some(covered as f64 / expected.expected_claims.len() as f64))
}

fn validate_reasoning_verdict_propagation(
    steps: &[ReasoningStep],
    reviews: &[ReasoningReview],
) -> Vec<String> {
    let verdicts = reviews
        .iter()
        .map(|review| (review.step_id.as_str(), review.verdict))
        .collect::<HashMap<_, _>>();
    let mut violations = Vec::new();
    for step in steps {
        if verdicts.get(step.id.as_str()) != Some(&ClaimVerdict::Supported) {
            continue;
        }
        for dependency in &step.depends_on {
            match verdicts.get(dependency.as_str()) {
                Some(ClaimVerdict::Supported) => {}
                Some(verdict) => violations.push(format!(
                    "supported_step_depends_on_non_supported_premise:{}:{}:{verdict:?}",
                    step.id, dependency
                )),
                None => violations.push(format!(
                    "supported_step_depends_on_unreviewed_premise:{}:{}",
                    step.id, dependency
                )),
            }
        }
    }
    violations
}

fn evaluate_reasoning_reviews(
    expected: &AnswerEvaluationCase,
    response: &AnswerResponse,
    answer_model_id: &str,
) -> Result<(Option<f64>, Option<f64>, usize), String> {
    if response.reasoning_steps.is_empty() {
        if !response.reasoning_reviews.is_empty() {
            return Err(format!(
                "Case {} has reasoning reviews without steps",
                expected.id
            ));
        }
        return Ok((None, None, 0));
    }
    if response.reasoning_reviews.is_empty() {
        return Ok((Some(0.0), Some(0.0), 0));
    }
    let step_evidence: HashMap<&str, HashSet<&str>> = response
        .reasoning_steps
        .iter()
        .map(|step| {
            (
                step.id.as_str(),
                step.evidence_ids.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    let available = response
        .citation_sources
        .iter()
        .map(|item| item.id.as_str())
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    let mut supported = 0usize;
    for review in &response.reasoning_reviews {
        let Some(allowed) = step_evidence.get(review.step_id.as_str()) else {
            return Err(format!(
                "Case {} reviewer referenced unknown step {}",
                expected.id, review.step_id
            ));
        };
        if review.reviewer_model_id.trim().is_empty()
            || review.reviewer_model_id.trim() == answer_model_id
            || !seen.insert(review.step_id.as_str())
            || review
                .evidence_ids
                .iter()
                .any(|id| !allowed.contains(id.as_str()) || !available.contains(id.as_str()))
            || (matches!(
                review.verdict,
                ClaimVerdict::Supported | ClaimVerdict::Contradicted
            ) && review.evidence_ids.is_empty())
        {
            return Err(format!(
                "Case {} has invalid reasoning review for {}",
                expected.id, review.step_id
            ));
        }
        if review.verdict == ClaimVerdict::Supported {
            supported += 1;
        }
    }
    if seen.len() != response.reasoning_steps.len() {
        return Err(format!(
            "Case {} reasoning reviewer covered {} of {} steps",
            expected.id,
            seen.len(),
            response.reasoning_steps.len()
        ));
    }
    let total = response.reasoning_steps.len();
    Ok((
        Some(seen.len() as f64 / total as f64),
        Some(supported as f64 / total as f64),
        total,
    ))
}

fn mean_present(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let values = values.flatten().collect::<Vec<_>>();
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn mean_optional(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let values = values.collect::<Vec<_>>();
    if values.is_empty() || values.iter().any(Option::is_none) {
        None
    } else {
        let present = values.into_iter().flatten().collect::<Vec<_>>();
        Some(present.iter().sum::<f64>() / present.len() as f64)
    }
}

fn validate_reasoning_graph(
    steps: &[ReasoningStep],
    expected_claims: &HashMap<&str, &ExpectedClaim>,
    observed_claim_ids: &HashSet<String>,
) -> (Vec<String>, bool) {
    let mut ids = HashSet::new();
    let mut invalid = Vec::new();
    for step in steps {
        if step.id.trim().is_empty() || !ids.insert(step.id.as_str()) {
            invalid.push(format!("duplicate_or_empty_step_id:{}", step.id));
        }
        for claim_id in &step.supports_claim_ids {
            if !expected_claims.contains_key(claim_id.as_str())
                && !observed_claim_ids.contains(claim_id)
            {
                invalid.push(format!("unknown_claim:{}:{}", step.id, claim_id));
            }
        }
    }
    let step_ids = steps
        .iter()
        .map(|step| step.id.as_str())
        .collect::<HashSet<_>>();
    let mut edges: HashMap<&str, Vec<&str>> = HashMap::new();
    for step in steps {
        for dependency in &step.depends_on {
            if !step_ids.contains(dependency.as_str()) {
                invalid.push(format!("unknown_dependency:{}:{}", step.id, dependency));
            } else {
                edges
                    .entry(step.id.as_str())
                    .or_default()
                    .push(dependency.as_str());
            }
        }
    }

    fn visit<'a>(
        node: &'a str,
        edges: &HashMap<&'a str, Vec<&'a str>>,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
    ) -> bool {
        if visiting.contains(node) {
            return true;
        }
        if visited.contains(node) {
            return false;
        }
        visiting.insert(node);
        if edges.get(node).is_some_and(|next| {
            next.iter()
                .any(|child| visit(child, edges, visiting, visited))
        }) {
            return true;
        }
        visiting.remove(node);
        visited.insert(node);
        false
    }

    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    let cycle = steps
        .iter()
        .any(|step| visit(step.id.as_str(), &edges, &mut visiting, &mut visited));
    (invalid, cycle)
}

pub fn validate_dataset(dataset: &AnswerEvaluationDataset) -> Result<(), String> {
    if dataset.version.trim().is_empty() || dataset.cases.is_empty() || dataset.cases.len() > 1000 {
        return Err("Answer dataset requires a version and 1..=1000 cases".to_string());
    }
    let mut case_ids = HashSet::new();
    for case in &dataset.cases {
        if case.id.trim().is_empty()
            || !case_ids.insert(case.id.as_str())
            || case.question.trim().is_empty()
        {
            return Err(format!(
                "Invalid or duplicate answer evaluation case: {}",
                case.id
            ));
        }
        if case.expected_claims.is_empty()
            || case.expected_claims.len() > 64
            || case.question.len() > 16_384
        {
            return Err(format!(
                "Case {} has no expected claims or exceeds question/claim limits",
                case.id
            ));
        }
        let evidence_ids = case
            .evidence
            .iter()
            .map(|item| item.id.as_str())
            .collect::<HashSet<_>>();
        if case.evidence.len() > 64
            || evidence_ids.len() != case.evidence.len()
            || case.evidence.iter().any(|item| {
                item.id.trim().is_empty()
                    || item.id.len() > 128
                    || item.source_path.trim().is_empty()
                    || item.source_path.len() > 1024
                    || item.text.trim().is_empty()
                    || item.text.len() > 32_768
            })
        {
            return Err(format!(
                "Case {} has invalid or oversized evidence",
                case.id
            ));
        }
        if case.reviewer_gold_claims.len() > 64 {
            return Err(format!("Case {} exceeds 64 reviewer gold labels", case.id));
        }
        let mut gold_ids = HashSet::new();
        for label in &case.reviewer_gold_claims {
            let annotators = label.annotator_ids.iter().collect::<HashSet<_>>();
            if label.id.trim().is_empty()
                || label.id.len() > 128
                || label.text.trim().is_empty()
                || label.text.len() > 4096
                || !gold_ids.insert(label.id.as_str())
                || label.evidence_ids.is_empty()
                || label.evidence_ids.len() > 16
                || label
                    .evidence_ids
                    .iter()
                    .any(|id| !evidence_ids.contains(id.as_str()))
                || label.annotator_ids.is_empty()
                || label.annotator_ids.len() > 8
                || label
                    .annotator_ids
                    .iter()
                    .any(|id| id.trim().is_empty() || id.len() > 128)
                || annotators.len() != label.annotator_ids.len()
                || (label.adjudicated && label.annotator_ids.len() < 2)
                || (!label.adjudicated && label.annotator_ids.len() != 1)
            {
                return Err(format!(
                    "Case {} has an invalid human gold label {}",
                    case.id, label.id
                ));
            }
        }
        crate::answer_domain_verifier::evaluate(&case.domain_checks, "")?;
        let mut claim_ids = HashSet::new();
        for claim in &case.expected_claims {
            if claim.id.trim().is_empty()
                || claim.id.len() > 128
                || !claim_ids.insert(claim.id.as_str())
                || claim.text.trim().is_empty()
                || claim.text.len() > 4096
                || claim.required_sources.is_empty()
                || claim.required_sources.len() > 16
            {
                return Err(format!("Case {} has an invalid expected claim", case.id));
            }
        }
        for group in &case.mutually_exclusive_claim_groups {
            let unique = group.iter().map(String::as_str).collect::<HashSet<_>>();
            if group.len() < 2
                || unique.len() != group.len()
                || group.iter().any(|id| !claim_ids.contains(id.as_str()))
            {
                return Err(format!(
                    "Case {} has an invalid mutually exclusive claim group",
                    case.id
                ));
            }
        }
    }
    Ok(())
}

fn normalize(value: &str) -> String {
    value.replace('\\', "/").trim_matches('/').to_lowercase()
}

fn lexical_similarity(left: &str, right: &str) -> f64 {
    let left = tokens(left);
    let right = tokens(right);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(&right).count() as f64;
    intersection / left.union(&right).count() as f64
}

fn tokens(value: &str) -> HashSet<String> {
    value
        .to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| token.chars().count() > 1)
        .map(str::to_string)
        .collect()
}

fn semantic_rate(count: usize, reviewed: usize) -> Option<f64> {
    if reviewed == 0 {
        None
    } else {
        Some(count as f64 / reviewed as f64)
    }
}

fn semantic_coverage(observed: usize, reviewed: usize) -> Option<f64> {
    if observed == 0 {
        None
    } else {
        Some(reviewed as f64 / observed as f64)
    }
}

fn semantic_review_coverage<'a>(cases: impl Iterator<Item = &'a AnswerCaseResult>) -> Option<f64> {
    let (observed, reviewed) = cases.fold((0usize, 0usize), |(observed, reviewed), case| {
        (
            observed + case.observed_claim_count,
            reviewed + case.semantic_reviewed_claim_count,
        )
    });
    semantic_coverage(observed, reviewed)
}

fn mean_non_empty(values: impl Iterator<Item = f64>) -> f64 {
    let values = values.collect::<Vec<_>>();
    let non_zero_cases = values.iter().filter(|value| **value != 0.0).count();
    if values.is_empty() || non_zero_cases == 0 {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confident_probabilities(verdict: ClaimVerdict) -> VerdictProbabilities {
        let low = 0.03;
        let other = 0.04;
        match verdict {
            ClaimVerdict::Supported => VerdictProbabilities {
                supported: 0.90,
                contradicted: low,
                insufficient_evidence: other,
                unverifiable: low,
            },
            ClaimVerdict::Contradicted => VerdictProbabilities {
                supported: low,
                contradicted: 0.90,
                insufficient_evidence: other,
                unverifiable: low,
            },
            ClaimVerdict::InsufficientEvidence => VerdictProbabilities {
                supported: low,
                contradicted: other,
                insufficient_evidence: 0.90,
                unverifiable: low,
            },
            ClaimVerdict::Unverifiable => VerdictProbabilities {
                supported: low,
                contradicted: other,
                insufficient_evidence: low,
                unverifiable: 0.90,
            },
        }
    }

    fn fixture() -> (AnswerEvaluationDataset, AnswerResponse) {
        (
            AnswerEvaluationDataset {
                version: "answer-v1".into(),
                cases: vec![AnswerEvaluationCase {
                    id: "case-1".into(),
                    question: "How does Kerberos validate tickets?".into(),
                    evidence: Vec::new(),
                    mutually_exclusive_claim_groups: Vec::new(),
                    domain_checks: Vec::new(),
                    reviewer_gold_claims: Vec::new(),
                    expected_claims: vec![
                        ExpectedClaim {
                            id: "claim-1".into(),
                            text: "Kerberos validates tickets using the service ticket and session key".into(),
                            required_sources: vec!["Security/kerberos.md".into()],
                        },
                        ExpectedClaim {
                            id: "claim-2".into(),
                            text: "The KDC issues ticket granting tickets".into(),
                            required_sources: vec!["Security/kdc.md".into()],
                        },
                    ],
                }],
            },
            AnswerResponse {
                case_id: "case-1".into(),
                model_id: "fixture-model".into(),
                answer: "Kerberos validates tickets and the KDC issues TGTs.".into(),
                reasoning_steps: Vec::new(),
                claim_reviews: Vec::new(),
                completeness_reviews: Vec::new(),
                reasoning_reviews: Vec::new(),
                reviewer_calibration_reviews: Vec::new(),
                claims: vec![
                    ObservedClaim {
                        id: String::new(),
                        text: "Kerberos validates tickets using the service ticket and session key".into(),
                        citation_ids: vec!["K1".into()],
                        expected_claim_id: Some("claim-1".into()),
                    },
                    ObservedClaim {
                        id: String::new(),
                        text: "The KDC issues ticket granting tickets".into(),
                        citation_ids: vec!["K9".into()],
                        expected_claim_id: Some("claim-2".into()),
                    },
                ],
                citation_sources: vec![CitationSource {
                    id: "K1".into(),
                    source_path: "Security/kerberos.md".into(),
                }],
            },
        )
    }

    #[test]
    fn evaluates_claim_coverage_and_citation_structure_without_claiming_semantic_truth() {
        let (dataset, response) = fixture();
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.expected_claim_coverage, 1.0);
        assert_eq!(report.metrics.citation_id_validity, 0.5);
        assert_eq!(report.metrics.citation_source_precision, 0.5);
        assert_eq!(
            report.metrics.semantic_correctness,
            "not_evaluated_requires_human_review_or_independent_judge"
        );
        assert_eq!(report.cases[0].invalid_citation_ids, vec!["K9"]);
    }

    #[test]
    fn rejects_missing_and_duplicate_responses() {
        let (dataset, response) = fixture();
        assert!(evaluate(dataset.clone(), Vec::new()).is_err());
        assert!(evaluate(dataset, vec![response.clone(), response]).is_err());
    }

    #[test]
    fn accepts_independent_claim_reviews_and_reports_hallucination_signals() {
        let (dataset, mut response) = fixture();
        response.claim_reviews = vec![
            ClaimReview {
                claim_id: "claim-1".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Supported,
                evidence_ids: vec!["K1".into()],
                rationale: Some("Evidence directly supports the claim".into()),
            },
            ClaimReview {
                claim_id: "claim-2".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Contradicted,
                evidence_ids: vec!["K1".into()],
                rationale: Some("Evidence conflicts with the claim".into()),
            },
        ];
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.supported_claim_rate, Some(0.5));
        assert_eq!(report.metrics.contradicted_claim_rate, Some(0.5));
        assert_eq!(
            report.metrics.semantic_correctness,
            "externally_supplied_independent_review_recorded_not_intrinsically_verified"
        );
    }

    #[test]
    fn accepts_reviews_keyed_by_stable_observed_claim_ids() {
        let (dataset, mut response) = fixture();
        response.claims[0].id = "observed-1".into();
        response.claim_reviews.push(ClaimReview {
            claim_id: "observed-1".into(),
            reviewer_model_id: "independent-reviewer".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: vec!["K1".into()],
            rationale: Some("Direct evidence".into()),
        });
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.semantic_reviewed_claim_count, 1);
        assert_eq!(report.metrics.supported_claim_rate, Some(1.0));
    }

    #[test]
    fn detects_exclusive_claims_from_lexical_matches_without_model_supplied_ids() {
        let (mut dataset, mut response) = fixture();
        dataset.cases[0].mutually_exclusive_claim_groups =
            vec![vec!["claim-1".into(), "claim-2".into()]];
        for claim in &mut response.claims {
            claim.expected_claim_id = None;
        }
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.contradiction_count, 1);
    }

    #[test]
    fn rejects_self_review_from_the_answer_model() {
        let (dataset, mut response) = fixture();
        response.claim_reviews.push(ClaimReview {
            claim_id: "claim-1".into(),
            reviewer_model_id: "fixture-model".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: vec!["K1".into()],
            rationale: None,
        });
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn detects_mutually_exclusive_claims_asserted_together() {
        let (mut dataset, response) = fixture();
        dataset.cases[0].mutually_exclusive_claim_groups =
            vec![vec!["claim-1".into(), "claim-2".into()]];
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.contradiction_count, 1);
        assert_eq!(report.cases[0].contradiction_count, 1);
    }

    #[test]
    fn rejects_unknown_reasoning_dependencies_and_unknown_claim_links() {
        let mut expected = HashMap::new();
        let claim = ExpectedClaim {
            id: "known".into(),
            text: "Known claim".into(),
            required_sources: vec!["source.md".into()],
        };
        expected.insert("known", &claim);
        let steps = vec![ReasoningStep {
            id: "step-1".into(),
            assertion: String::new(),
            evidence_ids: Vec::new(),
            depends_on: vec!["missing-step".into()],
            supports_claim_ids: vec!["missing-claim".into()],
        }];
        let (invalid, cycle) = validate_reasoning_graph(&steps, &expected, &HashSet::new());
        assert!(!cycle);
        assert_eq!(invalid.len(), 2);
    }

    #[test]
    fn validates_reasoning_dependency_graph_and_detects_cycles() {
        let expected = HashMap::new();
        let valid = vec![
            ReasoningStep {
                id: "premise".into(),
                assertion: String::new(),
                evidence_ids: vec![],
                depends_on: vec![],
                supports_claim_ids: vec![],
            },
            ReasoningStep {
                id: "conclusion".into(),
                assertion: String::new(),
                evidence_ids: vec![],
                depends_on: vec!["premise".into()],
                supports_claim_ids: vec![],
            },
        ];
        let (invalid, cycle) = validate_reasoning_graph(&valid, &expected, &HashSet::new());
        assert!(invalid.is_empty());
        assert!(!cycle);

        let cyclic = vec![
            ReasoningStep {
                id: "a".into(),
                assertion: String::new(),
                evidence_ids: vec![],
                depends_on: vec!["b".into()],
                supports_claim_ids: vec![],
            },
            ReasoningStep {
                id: "b".into(),
                assertion: String::new(),
                evidence_ids: vec![],
                depends_on: vec!["a".into()],
                supports_claim_ids: vec![],
            },
        ];
        let (_, cycle) = validate_reasoning_graph(&cyclic, &expected, &HashSet::new());
        assert!(cycle);
    }

    #[test]
    fn compares_multiple_models_on_the_same_complete_case_set() {
        let (dataset, response) = fixture();
        let mut second = response.clone();
        second.model_id = "second-model".into();
        let report = evaluate(dataset, vec![response, second]).unwrap();
        assert_eq!(report.model_comparison["fixture-model"].response_count, 1);
        assert_eq!(report.model_comparison["second-model"].response_count, 1);
        assert_eq!(report.cases.len(), 2);
    }

    #[test]
    fn rejects_unbalanced_model_comparison_case_sets() {
        let (mut dataset, response) = fixture();
        dataset.cases.push(AnswerEvaluationCase {
            id: "case-2".into(),
            question: "Second question".into(),
            evidence: Vec::new(),
            expected_claims: vec![ExpectedClaim {
                id: "claim-3".into(),
                text: "Second expected claim".into(),
                required_sources: vec!["Security/second.md".into()],
            }],
            mutually_exclusive_claim_groups: Vec::new(),
            domain_checks: Vec::new(),
            reviewer_gold_claims: Vec::new(),
        });
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn rejects_supported_review_without_evidence() {
        let (dataset, mut response) = fixture();
        response.claim_reviews.push(ClaimReview {
            claim_id: "claim-1".into(),
            reviewer_model_id: "independent-reviewer".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: Vec::new(),
            rationale: None,
        });
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn semantic_completeness_uses_independent_criterion_reviews() {
        let (dataset, mut response) = fixture();
        response.completeness_reviews = vec![
            CompletenessReview {
                criterion_id: "claim-1".into(),
                reviewer_model_id: "independent-reviewer".into(),
                covered: true,
                supporting_claim_ids: vec!["observed-1".into()],
                rationale: Some("The answer addresses the first required point.".into()),
            },
            CompletenessReview {
                criterion_id: "claim-2".into(),
                reviewer_model_id: "independent-reviewer".into(),
                covered: false,
                supporting_claim_ids: Vec::new(),
                rationale: Some("The answer omits the second required point.".into()),
            },
        ];
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.metrics.semantic_completeness_coverage, Some(0.5));
        assert_eq!(report.metrics.completeness, 0.5);
        assert_eq!(
            report.model_comparison["fixture-model"].semantic_completeness_coverage,
            Some(0.5)
        );
    }

    #[test]
    fn rejects_incomplete_or_self_authored_completeness_reviews() {
        let (dataset, mut response) = fixture();
        response.completeness_reviews = vec![CompletenessReview {
            criterion_id: "claim-1".into(),
            reviewer_model_id: "independent-reviewer".into(),
            covered: true,
            supporting_claim_ids: vec!["observed-1".into()],
            rationale: None,
        }];
        assert!(evaluate(dataset.clone(), vec![response.clone()]).is_err());

        response.completeness_reviews = vec![
            CompletenessReview {
                criterion_id: "claim-1".into(),
                reviewer_model_id: "fixture-model".into(),
                covered: true,
                supporting_claim_ids: vec!["observed-1".into()],
                rationale: None,
            },
            CompletenessReview {
                criterion_id: "claim-2".into(),
                reviewer_model_id: "fixture-model".into(),
                covered: false,
                supporting_claim_ids: Vec::new(),
                rationale: None,
            },
        ];
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn scores_reviewer_against_blind_human_gold_labels() {
        let (mut dataset, mut response) = fixture();
        dataset.cases[0].evidence = vec![EvaluationEvidence {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
            text: "The source states that Kerberos validates service tickets.".into(),
        }];
        dataset.cases[0].reviewer_gold_claims = vec![
            ReviewerGoldClaim {
                id: "gold-supported".into(),
                text: "Kerberos validates service tickets.".into(),
                evidence_ids: vec!["E1".into()],
                verdict: ClaimVerdict::Supported,
                annotator_ids: vec!["annotator-1".into(), "annotator-2".into()],
                adjudicated: true,
            },
            ReviewerGoldClaim {
                id: "gold-contradicted".into(),
                text: "Kerberos never uses service tickets.".into(),
                evidence_ids: vec!["E1".into()],
                verdict: ClaimVerdict::Contradicted,
                annotator_ids: vec!["annotator-1".into(), "annotator-2".into()],
                adjudicated: true,
            },
        ];
        response.citation_sources = vec![CitationSource {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
        }];
        response.reviewer_calibration_reviews = vec![
            ReviewerCalibrationReview {
                gold_claim_id: "gold-supported".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Supported,
                evidence_ids: vec!["E1".into()],
                probabilities: confident_probabilities(ClaimVerdict::Supported),
            },
            ReviewerCalibrationReview {
                gold_claim_id: "gold-contradicted".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Contradicted,
                evidence_ids: vec!["E1".into()],
                probabilities: confident_probabilities(ClaimVerdict::Contradicted),
            },
        ];
        let report = evaluate(dataset, vec![response]).unwrap();
        let calibration = report.metrics.reviewer_calibration.unwrap();
        assert_eq!(calibration.label_count, 2);
        assert_eq!(calibration.accuracy, 1.0);
        assert_eq!(calibration.macro_f1, 1.0);
        assert!(calibration.brier_score < 0.01);
        assert!((calibration.expected_calibration_error - 0.1).abs() < 1e-9);
        assert_eq!(calibration.reliability_bins[0].bin_index, 9);
    }

    #[test]
    fn rejects_reviewer_calibration_with_wrong_gold_verdict_evidence() {
        let (mut dataset, mut response) = fixture();
        dataset.cases[0].evidence = vec![EvaluationEvidence {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
            text: "Evidence".into(),
        }];
        dataset.cases[0].reviewer_gold_claims = vec![ReviewerGoldClaim {
            id: "gold-1".into(),
            text: "Claim".into(),
            evidence_ids: vec!["E1".into()],
            verdict: ClaimVerdict::Supported,
            annotator_ids: vec!["annotator-1".into(), "annotator-2".into()],
            adjudicated: true,
        }];
        response.citation_sources = vec![CitationSource {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
        }];
        response.reviewer_calibration_reviews = vec![ReviewerCalibrationReview {
            gold_claim_id: "gold-1".into(),
            reviewer_model_id: "independent-reviewer".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: vec!["unknown".into()],
            probabilities: confident_probabilities(ClaimVerdict::Supported),
        }];
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn rejects_non_normalized_reviewer_probabilities() {
        let (mut dataset, mut response) = fixture();
        dataset.cases[0].evidence = vec![EvaluationEvidence {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
            text: "Evidence".into(),
        }];
        dataset.cases[0].reviewer_gold_claims = vec![ReviewerGoldClaim {
            id: "gold-1".into(),
            text: "Claim".into(),
            evidence_ids: vec!["E1".into()],
            verdict: ClaimVerdict::Supported,
            annotator_ids: vec!["annotator-1".into(), "annotator-2".into()],
            adjudicated: true,
        }];
        response.citation_sources = vec![CitationSource {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
        }];
        response.reviewer_calibration_reviews = vec![ReviewerCalibrationReview {
            gold_claim_id: "gold-1".into(),
            reviewer_model_id: "independent-reviewer".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: vec!["E1".into()],
            probabilities: VerdictProbabilities {
                supported: 0.5,
                contradicted: 0.1,
                insufficient_evidence: 0.1,
                unverifiable: 0.1,
            },
        }];
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn rejects_missing_reviewer_gold_predictions() {
        let (mut dataset, response) = fixture();
        dataset.cases[0].evidence = vec![EvaluationEvidence {
            id: "E1".into(),
            source_path: "Security/kerberos.md".into(),
            text: "Evidence".into(),
        }];
        dataset.cases[0].reviewer_gold_claims = vec![ReviewerGoldClaim {
            id: "gold-1".into(),
            text: "Claim".into(),
            evidence_ids: vec!["E1".into()],
            verdict: ClaimVerdict::Supported,
            annotator_ids: vec!["annotator-1".into(), "annotator-2".into()],
            adjudicated: true,
        }];
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn evaluates_deterministic_arithmetic_domain_checks() {
        let (mut dataset, mut response) = fixture();
        dataset.cases[0].domain_checks = vec![crate::answer_domain_verifier::DomainCheck {
            id: "math-1".into(),
            kind: "arithmetic".into(),
            expression: Some("6*7".into()),
            ..Default::default()
        }];
        response.answer = "The answer is 42.".into();
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.cases[0].domain_check_pass_rate, Some(1.0));
    }

    #[test]
    fn semantic_completeness_is_not_averaged_when_any_case_is_unreviewed() {
        let (mut dataset, mut response) = fixture();
        dataset.cases.push(AnswerEvaluationCase {
            id: "case-2".into(),
            question: "Second question".into(),
            evidence: Vec::new(),
            expected_claims: vec![ExpectedClaim {
                id: "claim-3".into(),
                text: "Second expected claim".into(),
                required_sources: vec!["Security/second.md".into()],
            }],
            mutually_exclusive_claim_groups: Vec::new(),
            domain_checks: Vec::new(),
            reviewer_gold_claims: Vec::new(),
        });
        let second = AnswerResponse {
            case_id: "case-2".into(),
            model_id: "fixture-model".into(),
            answer: "Second expected claim".into(),
            claims: vec![ObservedClaim {
                id: "observed-1".into(),
                text: "Second expected claim".into(),
                citation_ids: vec![],
                expected_claim_id: Some("claim-3".into()),
            }],
            citation_sources: vec![],
            reasoning_steps: vec![],
            claim_reviews: vec![],
            completeness_reviews: vec![],
            reasoning_reviews: vec![],
            reviewer_calibration_reviews: vec![],
        };
        response.completeness_reviews = vec![
            CompletenessReview {
                criterion_id: "claim-1".into(),
                reviewer_model_id: "independent-reviewer".into(),
                covered: true,
                supporting_claim_ids: vec!["observed-1".into()],
                rationale: None,
            },
            CompletenessReview {
                criterion_id: "claim-2".into(),
                reviewer_model_id: "independent-reviewer".into(),
                covered: true,
                supporting_claim_ids: vec!["observed-2".into()],
                rationale: None,
            },
        ];
        let report = evaluate(dataset, vec![response, second]).unwrap();
        assert_eq!(report.metrics.semantic_completeness_coverage, None);
    }

    #[test]
    fn evaluates_semantic_reasoning_steps_with_independent_reviews() {
        let (dataset, mut response) = fixture();
        response.reasoning_steps = vec![
            ReasoningStep {
                id: "step-1".into(),
                assertion: "The cited source establishes premise A.".into(),
                evidence_ids: vec!["K1".into()],
                depends_on: vec![],
                supports_claim_ids: vec!["observed-1".into()],
            },
            ReasoningStep {
                id: "step-2".into(),
                assertion: "Premise A supports conclusion B.".into(),
                evidence_ids: vec!["K1".into()],
                depends_on: vec!["step-1".into()],
                supports_claim_ids: vec!["observed-1".into()],
            },
        ];
        response.reasoning_reviews = vec![
            ReasoningReview {
                step_id: "step-1".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Supported,
                evidence_ids: vec!["K1".into()],
                rationale: None,
            },
            ReasoningReview {
                step_id: "step-2".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::InsufficientEvidence,
                evidence_ids: vec![],
                rationale: None,
            },
        ];
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.cases[0].reasoning_review_coverage, Some(1.0));
        assert_eq!(report.cases[0].reasoning_semantic_validity, Some(0.5));
        assert_eq!(report.metrics.reasoning_reviewed_step_count, 2);
    }

    #[test]
    fn detects_unsupported_premise_propagation_into_supported_conclusion() {
        let (dataset, mut response) = fixture();
        response.citation_sources = vec![CitationSource {
            id: "K1".into(),
            source_path: "Security/kerberos.md".into(),
        }];
        response.reasoning_steps = vec![
            ReasoningStep {
                id: "premise".into(),
                assertion: "Premise is not established.".into(),
                evidence_ids: vec!["K1".into()],
                depends_on: vec![],
                supports_claim_ids: vec![],
            },
            ReasoningStep {
                id: "conclusion".into(),
                assertion: "Conclusion depends on the premise.".into(),
                evidence_ids: vec!["K1".into()],
                depends_on: vec!["premise".into()],
                supports_claim_ids: vec![],
            },
        ];
        response.reasoning_reviews = vec![
            ReasoningReview {
                step_id: "premise".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::InsufficientEvidence,
                evidence_ids: vec![],
                rationale: None,
            },
            ReasoningReview {
                step_id: "conclusion".into(),
                reviewer_model_id: "independent-reviewer".into(),
                verdict: ClaimVerdict::Supported,
                evidence_ids: vec!["K1".into()],
                rationale: None,
            },
        ];
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.cases[0].reasoning_consistency_validity, Some(0.0));
        assert_eq!(report.cases[0].reasoning_dependency_violations.len(), 1);
    }

    #[test]
    fn rejects_reasoning_reviews_for_unknown_steps() {
        let (dataset, mut response) = fixture();
        response.reasoning_steps = vec![ReasoningStep {
            id: "step-1".into(),
            assertion: "A testable proposition".into(),
            evidence_ids: vec!["K1".into()],
            depends_on: vec![],
            supports_claim_ids: vec![],
        }];
        response.reasoning_reviews = vec![ReasoningReview {
            step_id: "unknown".into(),
            reviewer_model_id: "independent-reviewer".into(),
            verdict: ClaimVerdict::Supported,
            evidence_ids: vec!["K1".into()],
            rationale: None,
        }];
        assert!(evaluate(dataset, vec![response]).is_err());
    }

    #[test]
    fn identifies_model_comparison_and_claim_precision() {
        let (dataset, response) = fixture();
        let report = evaluate(dataset, vec![response]).unwrap();
        assert_eq!(report.model_comparison["fixture-model"].response_count, 1);
        assert_eq!(report.metrics.observed_claim_precision, 1.0);
        assert_eq!(report.metrics.reasoning_structure_validity, None);
    }

    #[test]
    fn lexical_similarity_does_not_treat_empty_claims_as_matches() {
        assert_eq!(lexical_similarity("", "some evidence"), 0.0);
        assert_eq!(lexical_similarity("alpha beta", "alpha beta"), 1.0);
    }
}
