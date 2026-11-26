use crate::answer_evaluation::AnswerCaseResult;
use serde::Serialize;
use std::collections::HashMap;

const BOOTSTRAP_RESAMPLES: usize = 4_000;
const HIERARCHICAL_BOOTSTRAP_RESAMPLES: usize = 2_000;
const TIE_EPSILON: f64 = 1e-12;

#[derive(Debug, Clone, Serialize)]
pub struct HierarchicalMetricComparison {
    pub model_a: String,
    pub model_b: String,
    pub metric: String,
    pub higher_is_better: bool,
    pub paired_run_count: usize,
    pub unique_paired_case_count: usize,
    pub paired_observation_count: usize,
    pub mean_delta_b_minus_a: f64,
    pub confidence_level: f64,
    pub bootstrap_ci_lower: f64,
    pub bootstrap_ci_upper: f64,
    pub model_a_run_wins: usize,
    pub model_b_run_wins: usize,
    pub tied_runs: usize,
    pub run_level_sign_test_p_value: Option<f64>,
    pub holm_adjusted_p_value: Option<f64>,
    pub inference_scope: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairedMetricComparison {
    pub model_a: String,
    pub model_b: String,
    pub metric: String,
    pub higher_is_better: bool,
    pub paired_case_count: usize,
    /// Raw model_b minus model_a metric delta; interpret with higher_is_better.
    pub mean_delta_b_minus_a: f64,
    pub confidence_level: f64,
    pub bootstrap_ci_lower: f64,
    pub bootstrap_ci_upper: f64,
    pub model_a_wins: usize,
    pub model_b_wins: usize,
    pub ties: usize,
    pub two_sided_sign_test_p_value: Option<f64>,
    pub holm_adjusted_p_value: Option<f64>,
    pub inference_scope: &'static str,
}

#[derive(Clone, Copy)]
struct Metric {
    name: &'static str,
    score: fn(&AnswerCaseResult) -> Option<f64>,
}

const METRICS: &[Metric] = &[
    Metric {
        name: "expected_claim_coverage",
        score: |c| Some(c.expected_claim_coverage),
    },
    Metric {
        name: "semantic_completeness_coverage",
        score: |c| c.semantic_completeness_coverage,
    },
    Metric {
        name: "observed_claim_precision",
        score: |c| Some(c.observed_claim_precision),
    },
    Metric {
        name: "citation_id_validity",
        score: |c| Some(c.citation_id_validity),
    },
    Metric {
        name: "grounded_claim_rate",
        score: |c| Some(1.0 - c.unsupported_claim_rate),
    },
    Metric {
        name: "reasoning_dependency_consistency",
        score: |c| c.reasoning_consistency_validity,
    },
    Metric {
        name: "reasoning_structure_validity",
        score: |c| {
            if c.reasoning_step_count == 0 {
                None
            } else {
                Some(
                    if c.invalid_reasoning_dependencies.is_empty() && !c.reasoning_cycle {
                        1.0
                    } else {
                        0.0
                    },
                )
            }
        },
    },
    Metric {
        name: "semantic_supported_claim_rate",
        score: |c| c.supported_claim_rate,
    },
    Metric {
        name: "reasoning_semantic_validity",
        score: |c| c.reasoning_semantic_validity,
    },
    Metric {
        name: "reviewer_human_gold_macro_f1",
        score: |c| c.reviewer_calibration.as_ref().map(|m| m.macro_f1),
    },
    Metric {
        name: "reviewer_human_gold_brier_score",
        score: |c| c.reviewer_calibration.as_ref().map(|m| m.brier_score),
    },
    Metric {
        name: "reviewer_human_gold_ece",
        score: |c| {
            c.reviewer_calibration
                .as_ref()
                .map(|m| m.expected_calibration_error)
        },
    },
    Metric {
        name: "deterministic_domain_check_pass_rate",
        score: |c| c.domain_check_pass_rate,
    },
];

/// Paired, case-level bootstrap comparisons. Case IDs are the pairing key,
/// preventing comparisons over different question subsets.
fn higher_is_better(metric: &str) -> bool {
    !matches!(
        metric,
        "reviewer_human_gold_brier_score" | "reviewer_human_gold_ece"
    )
}

pub fn compare_hierarchical(
    repeated_runs: &[Vec<AnswerCaseResult>],
    dataset_fingerprint: &str,
) -> Vec<HierarchicalMetricComparison> {
    if repeated_runs.len() < 2 {
        return Vec::new();
    }
    let mut run_models: Vec<HashMap<&str, HashMap<&str, &AnswerCaseResult>>> = Vec::new();
    for run in repeated_runs {
        let mut models: HashMap<&str, HashMap<&str, &AnswerCaseResult>> = HashMap::new();
        for case in run {
            models
                .entry(case.model_id.as_str())
                .or_default()
                .insert(case.case_id.as_str(), case);
        }
        run_models.push(models);
    }
    let mut model_ids = run_models
        .iter()
        .flat_map(|run| run.keys().copied())
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    model_ids.sort_unstable();
    let mut output = Vec::new();
    for left_index in 0..model_ids.len() {
        for right_index in (left_index + 1)..model_ids.len() {
            let model_a = model_ids[left_index];
            let model_b = model_ids[right_index];
            for metric in METRICS {
                let mut run_deltas: Vec<Vec<f64>> = Vec::new();
                let mut unique_cases = std::collections::HashSet::new();
                for models in &run_models {
                    let (Some(left), Some(right)) = (models.get(model_a), models.get(model_b))
                    else {
                        continue;
                    };
                    let mut deltas = Vec::new();
                    for (case_id, left_case) in left {
                        let Some(right_case) = right.get(case_id) else {
                            continue;
                        };
                        let (Some(a), Some(b)) =
                            ((metric.score)(left_case), (metric.score)(right_case))
                        else {
                            continue;
                        };
                        if a.is_finite() && b.is_finite() {
                            deltas.push(b - a);
                            unique_cases.insert(*case_id);
                        }
                    }
                    if !deltas.is_empty() {
                        run_deltas.push(deltas);
                    }
                }
                if run_deltas.len() < 2 {
                    continue;
                }
                let observations = run_deltas.iter().map(Vec::len).sum::<usize>();
                let mean = run_deltas.iter().flatten().sum::<f64>() / observations as f64;
                let mut wins_a = 0usize;
                let mut wins_b = 0usize;
                let mut ties = 0usize;
                for values in &run_deltas {
                    let run_mean = values.iter().sum::<f64>() / values.len() as f64;
                    let oriented = if higher_is_better(metric.name) {
                        run_mean
                    } else {
                        -run_mean
                    };
                    if oriented > TIE_EPSILON {
                        wins_b += 1;
                    } else if oriented < -TIE_EPSILON {
                        wins_a += 1;
                    } else {
                        ties += 1;
                    }
                }
                let seed = stable_seed(dataset_fingerprint, model_a, model_b, metric.name);
                let (lower, upper) = hierarchical_bootstrap_interval(&run_deltas, seed);
                output.push(HierarchicalMetricComparison {
                    model_a: model_a.to_string(),
                    model_b: model_b.to_string(),
                    metric: metric.name.to_string(),
                    higher_is_better: higher_is_better(metric.name),
                    paired_run_count: run_deltas.len(),
                    unique_paired_case_count: unique_cases.len(),
                    paired_observation_count: observations,
                    mean_delta_b_minus_a: mean,
                    confidence_level: 0.95,
                    bootstrap_ci_lower: lower,
                    bootstrap_ci_upper: upper,
                    model_a_run_wins: wins_a,
                    model_b_run_wins: wins_b,
                    tied_runs: ties,
                    run_level_sign_test_p_value: sign_test_p_value(wins_a, wins_b),
                    holm_adjusted_p_value: None,
                    inference_scope:
                        "hierarchical_bootstrap_resampling_runs_then_cases_within_each_sampled_run",
                });
            }
        }
    }
    let mut ranked = output
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.run_level_sign_test_p_value.map(|p| (index, p)))
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
    let count = ranked.len();
    let mut adjusted_so_far: f64 = 0.0;
    for (rank, (index, p)) in ranked.into_iter().enumerate() {
        adjusted_so_far = adjusted_so_far.max((p * (count - rank) as f64).min(1.0));
        output[index].holm_adjusted_p_value = Some(adjusted_so_far);
    }
    output
}

fn hierarchical_bootstrap_interval(runs: &[Vec<f64>], seed: u64) -> (f64, f64) {
    let mut state = seed;
    let mut means = Vec::with_capacity(HIERARCHICAL_BOOTSTRAP_RESAMPLES);
    for _ in 0..HIERARCHICAL_BOOTSTRAP_RESAMPLES {
        let mut total = 0.0;
        let mut count = 0usize;
        for _ in 0..runs.len() {
            let selected_run = (next_random(&mut state) as usize) % runs.len();
            let values = &runs[selected_run];
            for _ in 0..values.len() {
                let selected_case = (next_random(&mut state) as usize) % values.len();
                total += values[selected_case];
                count += 1;
            }
        }
        means.push(total / count as f64);
    }
    means.sort_by(f64::total_cmp);
    let lower = ((HIERARCHICAL_BOOTSTRAP_RESAMPLES as f64) * 0.025).floor() as usize;
    let upper = ((HIERARCHICAL_BOOTSTRAP_RESAMPLES as f64) * 0.975).floor() as usize;
    (
        means[lower.min(means.len() - 1)],
        means[upper.min(means.len() - 1)],
    )
}

pub fn compare(
    cases: &[AnswerCaseResult],
    dataset_fingerprint: &str,
) -> Vec<PairedMetricComparison> {
    let mut by_model: HashMap<&str, HashMap<&str, &AnswerCaseResult>> = HashMap::new();
    for case in cases {
        by_model
            .entry(case.model_id.as_str())
            .or_default()
            .insert(case.case_id.as_str(), case);
    }
    let mut model_ids = by_model.keys().copied().collect::<Vec<_>>();
    model_ids.sort_unstable();
    let mut output = Vec::new();

    for left_index in 0..model_ids.len() {
        for right_index in (left_index + 1)..model_ids.len() {
            let model_a = model_ids[left_index];
            let model_b = model_ids[right_index];
            let left = &by_model[model_a];
            let right = &by_model[model_b];
            for metric in METRICS {
                let mut paired = left
                    .iter()
                    .filter_map(|(case_id, left_case)| {
                        let right_case = right.get(case_id)?;
                        Some(((metric.score)(left_case)?, (metric.score)(right_case)?))
                    })
                    .filter(|(a, b)| a.is_finite() && b.is_finite())
                    .map(|(a, b)| b - a)
                    .collect::<Vec<_>>();
                if paired.is_empty() {
                    continue;
                }
                paired.sort_by(f64::total_cmp);
                let mean_delta = paired.iter().sum::<f64>() / paired.len() as f64;
                let mut wins_a = 0usize;
                let mut wins_b = 0usize;
                let mut ties = 0usize;
                for delta in &paired {
                    let oriented = if higher_is_better(metric.name) {
                        *delta
                    } else {
                        -*delta
                    };
                    if oriented > TIE_EPSILON {
                        wins_b += 1;
                    } else if oriented < -TIE_EPSILON {
                        wins_a += 1;
                    } else {
                        ties += 1;
                    }
                }
                let seed = stable_seed(dataset_fingerprint, model_a, model_b, metric.name);
                let (ci_lower, ci_upper) = bootstrap_interval(&paired, seed);
                output.push(PairedMetricComparison {
                    model_a: model_a.to_string(),
                    model_b: model_b.to_string(),
                    metric: metric.name.to_string(),
                    higher_is_better: higher_is_better(metric.name),
                    paired_case_count: paired.len(),
                    mean_delta_b_minus_a: mean_delta,
                    confidence_level: 0.95,
                    bootstrap_ci_lower: ci_lower,
                    bootstrap_ci_upper: ci_upper,
                    model_a_wins: wins_a,
                    model_b_wins: wins_b,
                    ties,
                    two_sided_sign_test_p_value: sign_test_p_value(wins_a, wins_b),
                    holm_adjusted_p_value: None,
                    inference_scope: "paired_case_sampling_uncertainty_not_run_to_run_variance_or_causal_model_superiority",
                });
            }
        }
    }
    // Correct the family-wise error rate across every reported model/metric
    // hypothesis using Holm-Bonferroni. Missing p-values (all ties) are omitted.
    let mut ranked = output
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.two_sided_sign_test_p_value.map(|p| (index, p)))
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| left.1.total_cmp(&right.1));
    let hypothesis_count = ranked.len();
    let mut adjusted_so_far: f64 = 0.0;
    for (rank, (index, raw_p)) in ranked.into_iter().enumerate() {
        let adjusted = (raw_p * (hypothesis_count - rank) as f64).min(1.0);
        adjusted_so_far = adjusted_so_far.max(adjusted);
        output[index].holm_adjusted_p_value = Some(adjusted_so_far);
    }
    output
}

fn stable_seed(dataset: &str, a: &str, b: &str, metric: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in dataset
        .bytes()
        .chain(a.bytes())
        .chain(b.bytes())
        .chain(metric.bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash.max(1)
}

fn next_random(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    (*state).wrapping_mul(0x2545f4914f6cdd1d)
}

fn bootstrap_interval(values: &[f64], seed: u64) -> (f64, f64) {
    let mut state = seed;
    let mut means = Vec::with_capacity(BOOTSTRAP_RESAMPLES);
    for _ in 0..BOOTSTRAP_RESAMPLES {
        let mut total = 0.0;
        for _ in 0..values.len() {
            let index = (next_random(&mut state) as usize) % values.len();
            total += values[index];
        }
        means.push(total / values.len() as f64);
    }
    means.sort_by(f64::total_cmp);
    let lower = ((BOOTSTRAP_RESAMPLES as f64) * 0.025).floor() as usize;
    let upper = ((BOOTSTRAP_RESAMPLES as f64) * 0.975).floor() as usize;
    (
        means[lower.min(means.len() - 1)],
        means[upper.min(means.len() - 1)],
    )
}

fn sign_test_p_value(wins_a: usize, wins_b: usize) -> Option<f64> {
    let n = wins_a + wins_b;
    if n == 0 {
        return None;
    }
    let mut weights = Vec::with_capacity(n + 1);
    weights.push(1.0f64);
    for k in 1..=n {
        weights.push(weights[k - 1] * (n - k + 1) as f64 / k as f64);
    }
    let total = weights.iter().sum::<f64>();
    let tail_count = wins_a.min(wins_b);
    let tail = weights.iter().take(tail_count + 1).sum::<f64>() / total;
    Some((2.0 * tail).min(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(id: &str, model: &str, coverage: f64) -> AnswerCaseResult {
        AnswerCaseResult {
            case_id: id.into(),
            model_id: model.into(),
            expected_claim_count: 1,
            observed_claim_count: 1,
            matched_expected_claims: 1,
            expected_claim_coverage: coverage,
            semantic_completeness_coverage: None,
            citation_source_precision: 1.0,
            citation_id_validity: 1.0,
            unsupported_claim_rate: 0.0,
            observed_claim_precision: coverage,
            reasoning_step_count: 0,
            reasoning_review_coverage: None,
            reasoning_semantic_validity: None,
            reasoning_consistency_validity: None,
            reasoning_dependency_violations: Vec::new(),
            reasoning_reviewed_step_count: 0,
            domain_check_pass_rate: None,
            domain_check_passed_count: 0,
            domain_check_evaluated_count: 0,
            domain_check_unavailable_count: 0,
            domain_check_results: Vec::new(),
            reviewer_calibration: None,
            invalid_reasoning_dependencies: Vec::new(),
            reasoning_cycle: false,
            contradiction_count: 0,
            semantic_review_coverage: None,
            supported_claim_rate: None,
            contradicted_claim_rate: None,
            insufficient_evidence_claim_rate: None,
            unverifiable_claim_rate: None,
            semantic_reviewed_claim_count: 0,
            supported_claim_count: 0,
            contradicted_claim_count: 0,
            insufficient_evidence_claim_count: 0,
            unverifiable_claim_count: 0,
            semantic_reviewer_ids: Vec::new(),
            invalid_citation_ids: Vec::new(),
            unmatched_claims: Vec::new(),
        }
    }

    #[test]
    fn lower_is_better_calibration_metrics_reverse_win_direction() {
        let mut a = case("c1", "a", 0.9);
        let mut b = case("c1", "b", 0.8);
        let metrics = |brier, ece| crate::answer_evaluation::ReviewerCalibrationMetrics {
            label_count: 4,
            adjudicated_label_count: 4,
            single_annotator_label_count: 0,
            gold_standard_status: "fully_adjudicated_multi_annotator",
            accuracy: 0.9,
            macro_precision: 0.9,
            macro_recall: 0.9,
            macro_f1: 0.9,
            brier_score: brier,
            expected_calibration_error: ece,
            reliability_bins: Vec::new(),
            per_class: Vec::new(),
        };
        a.reviewer_calibration = Some(metrics(0.2, 0.15));
        b.reviewer_calibration = Some(metrics(0.1, 0.05));
        let comparisons = compare(&[a, b], "fingerprint");
        let brier = comparisons
            .iter()
            .find(|item| item.metric == "reviewer_human_gold_brier_score")
            .unwrap();
        assert!(!brier.higher_is_better);
        assert!(brier.mean_delta_b_minus_a < 0.0);
        assert_eq!(brier.model_b_wins, 1);
    }

    #[test]
    fn hierarchical_bootstrap_resamples_runs_and_paired_cases() {
        let runs = vec![
            vec![
                case("c1", "a", 0.0),
                case("c2", "a", 0.5),
                case("c1", "b", 1.0),
                case("c2", "b", 1.0),
            ],
            vec![
                case("c1", "a", 0.5),
                case("c2", "a", 0.5),
                case("c1", "b", 1.0),
                case("c2", "b", 1.0),
            ],
            vec![
                case("c1", "a", 0.0),
                case("c2", "a", 0.0),
                case("c1", "b", 0.5),
                case("c2", "b", 1.0),
            ],
        ];
        let first = compare_hierarchical(&runs, "dataset");
        let second = compare_hierarchical(&runs, "dataset");
        assert_eq!(first.len(), second.len());
        let coverage = first
            .iter()
            .find(|item| item.metric == "expected_claim_coverage")
            .unwrap();
        assert_eq!(coverage.paired_run_count, 3);
        assert_eq!(coverage.unique_paired_case_count, 2);
        assert_eq!(coverage.paired_observation_count, 6);
        assert!(coverage.bootstrap_ci_lower <= coverage.mean_delta_b_minus_a);
        assert!(coverage.bootstrap_ci_upper >= coverage.mean_delta_b_minus_a);
        assert_eq!(
            coverage.bootstrap_ci_lower,
            second
                .iter()
                .find(|item| item.metric == "expected_claim_coverage")
                .unwrap()
                .bootstrap_ci_lower
        );
    }

    #[test]
    fn compares_models_on_paired_case_ids_and_is_reproducible() {
        let cases = vec![
            case("c1", "a", 0.0),
            case("c2", "a", 0.5),
            case("c3", "a", 1.0),
            case("c1", "b", 1.0),
            case("c2", "b", 1.0),
            case("c3", "b", 1.0),
        ];
        let first = compare(&cases, "fingerprint");
        let second = compare(&cases, "fingerprint");
        assert_eq!(first.len(), second.len());
        assert_eq!(first[0].bootstrap_ci_lower, second[0].bootstrap_ci_lower);
        assert_eq!(first[0].model_b_wins, 2);
        assert_eq!(first[0].ties, 1);
        assert!(first[0].mean_delta_b_minus_a > 0.0);
    }

    #[test]
    fn reports_no_sign_test_when_all_pairs_tie() {
        assert_eq!(sign_test_p_value(0, 0), None);
        assert_eq!(sign_test_p_value(5, 5), Some(1.0));
    }
}
