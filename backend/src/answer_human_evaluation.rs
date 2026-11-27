use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const MAX_REVIEW_ITEMS: usize = 4_000;
const MAX_REPORT_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HumanAnswerVerdict {
    Correct,
    PartiallyCorrect,
    Incorrect,
    Ungradable,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HumanAnswerReview {
    pub case_id: String,
    pub model_id: String,
    pub verdict: HumanAnswerVerdict,
    pub reviewer_id: String,
    pub rationale: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HumanAnswerReviewSubmission {
    pub run_id: String,
    pub dataset_fingerprint: String,
    pub reviews: Vec<HumanAnswerReview>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HumanAnswerModelMetrics {
    pub model_id: String,
    pub total_answers: usize,
    pub adjudicated_answers: usize,
    pub ungradable_answers: usize,
    pub correct_answers: usize,
    pub partially_correct_answers: usize,
    pub incorrect_answers: usize,
    pub adjudication_coverage: f64,
    pub strict_exact_accuracy: Option<f64>,
    pub partial_credit_accuracy: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HumanAnswerEvaluationReport {
    pub format: &'static str,
    pub run_id: String,
    pub dataset_fingerprint: String,
    pub dataset_version: String,
    pub created_at_unix: u64,
    pub total_answers: usize,
    pub adjudicated_answers: usize,
    pub ungradable_answers: usize,
    pub correct_answers: usize,
    pub partially_correct_answers: usize,
    pub incorrect_answers: usize,
    pub adjudication_coverage: f64,
    pub strict_exact_accuracy: Option<f64>,
    pub partial_credit_accuracy: Option<f64>,
    pub model_metrics: Vec<HumanAnswerModelMetrics>,
    pub reviews: Vec<HumanAnswerReview>,
    pub interpretation: &'static str,
}

#[derive(Default)]
struct Counts {
    total: usize,
    correct: usize,
    partial: usize,
    incorrect: usize,
    ungradable: usize,
}

impl Counts {
    fn add(&mut self, verdict: HumanAnswerVerdict) {
        self.total += 1;
        match verdict {
            HumanAnswerVerdict::Correct => self.correct += 1,
            HumanAnswerVerdict::PartiallyCorrect => self.partial += 1,
            HumanAnswerVerdict::Incorrect => self.incorrect += 1,
            HumanAnswerVerdict::Ungradable => self.ungradable += 1,
        }
    }
    fn adjudicated(&self) -> usize {
        self.correct + self.partial + self.incorrect
    }
    fn exact(&self) -> Option<f64> {
        let n = self.adjudicated();
        (n > 0).then(|| self.correct as f64 / n as f64)
    }
    fn partial_credit(&self) -> Option<f64> {
        let n = self.adjudicated();
        (n > 0).then(|| (self.correct as f64 + 0.5 * self.partial as f64) / n as f64)
    }
    fn model_metrics(&self, model_id: String) -> HumanAnswerModelMetrics {
        HumanAnswerModelMetrics {
            model_id,
            total_answers: self.total,
            adjudicated_answers: self.adjudicated(),
            ungradable_answers: self.ungradable,
            correct_answers: self.correct,
            partially_correct_answers: self.partial,
            incorrect_answers: self.incorrect,
            adjudication_coverage: ratio(self.adjudicated(), self.total),
            strict_exact_accuracy: self.exact(),
            partial_credit_accuracy: self.partial_credit(),
        }
    }
}

fn ratio(n: usize, d: usize) -> f64 {
    if d == 0 {
        0.0
    } else {
        n as f64 / d as f64
    }
}

pub fn evaluate_submission(
    benchmark: &Value,
    submission: HumanAnswerReviewSubmission,
) -> Result<HumanAnswerEvaluationReport, String> {
    if Uuid::parse_str(&submission.run_id).is_err() {
        return Err("run_id must be a UUID from a persisted answer benchmark".into());
    }
    if submission.dataset_fingerprint.len() != 64
        || !submission
            .dataset_fingerprint
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
    {
        return Err("dataset_fingerprint must be a 64-character SHA-256 hex digest".into());
    }
    let report = benchmark
        .get("report")
        .ok_or("Persisted benchmark has no report object")?;
    let run_id = report
        .get("run_id")
        .and_then(Value::as_str)
        .ok_or("Persisted benchmark report has no run_id")?;
    let fingerprint = report
        .get("dataset_fingerprint")
        .and_then(Value::as_str)
        .ok_or("Persisted benchmark report has no dataset fingerprint")?;
    let dataset_value = benchmark
        .get("dataset")
        .cloned()
        .ok_or("Persisted benchmark does not retain its source Answer Evaluation Dataset")?;
    let dataset: crate::answer_evaluation::AnswerEvaluationDataset =
        serde_json::from_value(dataset_value)
            .map_err(|error| format!("Persisted answer dataset is invalid: {error}"))?;
    crate::answer_evaluation::validate_dataset(&dataset)?;
    let dataset_bytes = serde_json::to_vec(&dataset)
        .map_err(|error| format!("Persisted answer dataset could not be fingerprinted: {error}"))?;
    let actual_fingerprint = hex::encode(sha2::Sha256::digest(&dataset_bytes));
    if actual_fingerprint != fingerprint {
        return Err(
            "Persisted answer dataset content does not match its report fingerprint".into(),
        );
    }
    if run_id != submission.run_id {
        return Err("Submitted run_id does not match the persisted benchmark".into());
    }
    if fingerprint != submission.dataset_fingerprint {
        return Err("Submitted dataset fingerprint does not match the persisted benchmark".into());
    }

    let responses = benchmark
        .get("responses")
        .and_then(Value::as_array)
        .ok_or("Persisted benchmark has no response array")?;
    if responses.is_empty() || responses.len() > MAX_REVIEW_ITEMS {
        return Err(format!(
            "Benchmark must contain 1 to {MAX_REVIEW_ITEMS} responses"
        ));
    }
    let mut expected = HashSet::with_capacity(responses.len());
    let mut model_totals = BTreeMap::<String, usize>::new();
    for response in responses {
        let case_id = response
            .get("case_id")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .ok_or("Benchmark response has an empty case_id")?;
        let model_id = response
            .get("model_id")
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .ok_or("Benchmark response has an empty model_id")?;
        if !expected.insert((case_id.to_string(), model_id.to_string())) {
            return Err("Persisted benchmark contains duplicate case/model responses".into());
        }
        *model_totals.entry(model_id.to_string()).or_default() += 1;
    }
    if expected.len() != dataset.cases.len().saturating_mul(model_totals.len()) {
        return Err(
            "Benchmark response matrix is incomplete for the persisted dataset and selected models"
                .into(),
        );
    }
    for model_id in model_totals.keys() {
        for case in &dataset.cases {
            if !expected.contains(&(case.id.clone(), model_id.clone())) {
                return Err(format!(
                    "Benchmark is missing response for model {model_id} and case {}",
                    case.id
                ));
            }
        }
    }
    if submission.reviews.len() != expected.len() {
        return Err(format!(
            "Human adjudication must contain exactly {} reviews, received {}",
            expected.len(),
            submission.reviews.len()
        ));
    }
    let mut seen = HashSet::with_capacity(submission.reviews.len());
    let mut counts = BTreeMap::<String, Counts>::new();
    for review in &submission.reviews {
        if review.case_id.trim().is_empty()
            || review.model_id.trim().is_empty()
            || review.reviewer_id.trim().is_empty()
            || review.reviewer_id.len() > 128
            || review.rationale.trim().is_empty()
            || review.rationale.len() > 4_096
        {
            return Err("Every human review requires case_id, model_id, reviewer_id, and a rationale (maximum 4096 bytes)".into());
        }
        let key = (review.case_id.clone(), review.model_id.clone());
        if !expected.contains(&key) {
            return Err(format!(
                "Human review references an unknown benchmark response: {}/{}",
                review.case_id, review.model_id
            ));
        }
        if !seen.insert(key) {
            return Err("Human review contains a duplicate case/model pair".into());
        }
        counts
            .entry(review.model_id.clone())
            .or_default()
            .add(review.verdict);
    }
    if seen.len() != expected.len() {
        return Err("Human adjudication is incomplete".into());
    }

    let mut aggregate = Counts::default();
    let mut model_metrics = Vec::with_capacity(model_totals.len());
    for (model_id, expected_count) in model_totals {
        let evaluated = counts.remove(&model_id).unwrap_or_default();
        if evaluated.total != expected_count {
            return Err(format!("Human review count mismatch for model {model_id}"));
        }
        aggregate.total += evaluated.total;
        aggregate.correct += evaluated.correct;
        aggregate.partial += evaluated.partial;
        aggregate.incorrect += evaluated.incorrect;
        aggregate.ungradable += evaluated.ungradable;
        model_metrics.push(evaluated.model_metrics(model_id));
    }
    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| format!("System clock is before UNIX epoch: {e}"))?
        .as_secs();
    Ok(HumanAnswerEvaluationReport {
        format: "crai-human-answer-evaluation-v1", run_id: submission.run_id,
        dataset_fingerprint: submission.dataset_fingerprint,
        dataset_version: dataset.version,
        created_at_unix,
        total_answers: aggregate.total, adjudicated_answers: aggregate.adjudicated(),
        ungradable_answers: aggregate.ungradable, correct_answers: aggregate.correct,
        partially_correct_answers: aggregate.partial, incorrect_answers: aggregate.incorrect,
        adjudication_coverage: ratio(aggregate.adjudicated(), aggregate.total),
        strict_exact_accuracy: aggregate.exact(), partial_credit_accuracy: aggregate.partial_credit(),
        model_metrics, reviews: submission.reviews,
        interpretation: "strict_exact_accuracy counts only human-labeled correct answers among correct, partially_correct, and incorrect labels; ungradable answers are excluded from the accuracy denominator and reported separately",
    })
}

pub fn persist_submission(
    directory: &Path,
    submission: HumanAnswerReviewSubmission,
) -> Result<HumanAnswerEvaluationReport, String> {
    let root = directory
        .canonicalize()
        .map_err(|e| format!("Answer report directory is unavailable: {e}"))?;
    let suffix = format!("_{}.json", submission.run_id);
    let mut candidates = Vec::new();
    for entry in fs::read_dir(&root)
        .map_err(|e| format!("Answer report directory could not be listed: {e}"))?
    {
        let entry = entry.map_err(|e| format!("Answer report entry could not be read: {e}"))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("benchmark_") && name.ends_with(&suffix) {
            let canonical = entry
                .path()
                .canonicalize()
                .map_err(|e| format!("Benchmark report path is invalid: {e}"))?;
            if canonical.starts_with(&root) && canonical.is_file() {
                candidates.push(canonical);
            }
        }
    }
    if candidates.len() != 1 {
        return Err(if candidates.is_empty() {
            "No persisted single-run benchmark was found for this run_id".into()
        } else {
            "Multiple persisted benchmark files match this run_id".into()
        });
    }
    let report_path = &candidates[0];
    let metadata = fs::metadata(report_path)
        .map_err(|e| format!("Benchmark report metadata could not be read: {e}"))?;
    if metadata.len() > MAX_REPORT_BYTES {
        return Err("Persisted benchmark report exceeds the 64 MiB safety limit".into());
    }
    let bytes = fs::read(report_path)
        .map_err(|e| format!("Persisted benchmark report could not be read: {e}"))?;
    let benchmark: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Persisted benchmark JSON is invalid: {e}"))?;
    let evaluation = evaluate_submission(&benchmark, submission)?;
    let target = root.join(format!("human_review_{}.json", evaluation.run_id));
    let serialized = serde_json::to_vec_pretty(&evaluation)
        .map_err(|e| format!("Human evaluation could not be serialized: {e}"))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                "Human evaluation already exists for this benchmark run; refusing to overwrite it"
                    .to_string()
            } else {
                format!("Human evaluation file could not be created: {e}")
            }
        })?;
    if let Err(e) = file.write_all(&serialized).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&target);
        return Err(format!(
            "Human evaluation could not be durably written: {e}"
        ));
    }
    Ok(evaluation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (Value, HumanAnswerReviewSubmission) {
        let run_id = Uuid::new_v4().to_string();
        let dataset: crate::answer_evaluation::AnswerEvaluationDataset = serde_json::from_value(json!({
            "version":"human-gold-v1",
            "cases":[
                {"id":"cpp-001","question":"Explain the C++ rule.","expected_claims":[{"id":"c1","text":"A required fact.","required_sources":["cpp.md"]}],"evidence":[{"id":"E1","source_path":"cpp.md","text":"The C++ source fact."}]},
                {"id":"rust-001","question":"Explain the Rust rule.","expected_claims":[{"id":"c1","text":"A required fact.","required_sources":["rust.md"]}],"evidence":[{"id":"E1","source_path":"rust.md","text":"The Rust source fact."}]},
                {"id":"linux-001","question":"Explain the Linux rule.","expected_claims":[{"id":"c1","text":"A required fact.","required_sources":["linux.md"]}],"evidence":[{"id":"E1","source_path":"linux.md","text":"The Linux source fact."}]}
            ]
        })).unwrap();
        let fingerprint = hex::encode(sha2::Sha256::digest(serde_json::to_vec(&dataset).unwrap()));
        let benchmark = json!({
            "report": {"run_id": run_id, "dataset_fingerprint": fingerprint},
            "dataset": dataset,
            "responses": [
                {"case_id":"cpp-001","model_id":"model-a"},
                {"case_id":"rust-001","model_id":"model-a"},
                {"case_id":"linux-001","model_id":"model-a"},
                {"case_id":"cpp-001","model_id":"model-b"},
                {"case_id":"rust-001","model_id":"model-b"},
                {"case_id":"linux-001","model_id":"model-b"}
            ]
        });
        let reviews = vec![
            HumanAnswerReview {
                case_id: "cpp-001".into(),
                model_id: "model-a".into(),
                verdict: HumanAnswerVerdict::Correct,
                reviewer_id: "human-1".into(),
                rationale: "All required facts are correct.".into(),
            },
            HumanAnswerReview {
                case_id: "rust-001".into(),
                model_id: "model-a".into(),
                verdict: HumanAnswerVerdict::PartiallyCorrect,
                reviewer_id: "human-1".into(),
                rationale: "A required caveat is missing.".into(),
            },
            HumanAnswerReview {
                case_id: "linux-001".into(),
                model_id: "model-a".into(),
                verdict: HumanAnswerVerdict::Incorrect,
                reviewer_id: "human-1".into(),
                rationale: "The central behavior is incorrect.".into(),
            },
            HumanAnswerReview {
                case_id: "cpp-001".into(),
                model_id: "model-b".into(),
                verdict: HumanAnswerVerdict::Ungradable,
                reviewer_id: "human-1".into(),
                rationale: "The response cannot be graded.".into(),
            },
            HumanAnswerReview {
                case_id: "rust-001".into(),
                model_id: "model-b".into(),
                verdict: HumanAnswerVerdict::Ungradable,
                reviewer_id: "human-1".into(),
                rationale: "The response cannot be graded.".into(),
            },
            HumanAnswerReview {
                case_id: "linux-001".into(),
                model_id: "model-b".into(),
                verdict: HumanAnswerVerdict::Ungradable,
                reviewer_id: "human-1".into(),
                rationale: "The response cannot be graded.".into(),
            },
        ];
        (
            benchmark,
            HumanAnswerReviewSubmission {
                run_id,
                dataset_fingerprint: fingerprint,
                reviews,
            },
        )
    }

    #[test]
    fn exact_accuracy_excludes_ungradable_and_reports_partial_credit() {
        let (benchmark, submission) = fixture();
        let report = evaluate_submission(&benchmark, submission).unwrap();
        assert_eq!(report.total_answers, 6);
        assert_eq!(report.adjudicated_answers, 3);
        assert_eq!(report.ungradable_answers, 3);
        assert_eq!(report.strict_exact_accuracy, Some(1.0 / 3.0));
        assert_eq!(report.partial_credit_accuracy, Some(0.5));
        assert_eq!(report.model_metrics.len(), 2);
    }

    #[test]
    fn rejects_missing_unknown_duplicate_and_mismatched_labels() {
        let (benchmark, mut submission) = fixture();
        submission.reviews.pop();
        assert!(evaluate_submission(&benchmark, submission).is_err());

        let (benchmark, mut submission) = fixture();
        submission.reviews[0].case_id = "unknown".into();
        assert!(evaluate_submission(&benchmark, submission).is_err());

        let (benchmark, mut submission) = fixture();
        submission.reviews[1].case_id = submission.reviews[0].case_id.clone();
        submission.reviews[1].model_id = submission.reviews[0].model_id.clone();
        assert!(evaluate_submission(&benchmark, submission).is_err());

        let (benchmark, mut submission) = fixture();
        submission.dataset_fingerprint = "b".repeat(64);
        assert!(evaluate_submission(&benchmark, submission).is_err());

        let (mut benchmark, submission) = fixture();
        benchmark["dataset"]["cases"][0]["question"] = serde_json::json!("tampered question");
        assert!(evaluate_submission(&benchmark, submission)
            .unwrap_err()
            .contains("does not match its report fingerprint"));
    }

    #[test]
    fn rejects_empty_rationales() {
        let (benchmark, mut submission) = fixture();
        submission.reviews[0].rationale.clear();
        assert!(evaluate_submission(&benchmark, submission).is_err());
    }
}
