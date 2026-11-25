use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Digest;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EvidenceCase {
    pub id: String,
    pub section_index: usize,
    pub expected_quote: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvidenceCaseResult {
    pub id: String,
    pub section_index: usize,
    pub evidence_quote_sha256: String,
    pub passed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AcquisitionEvaluationReport {
    pub format: String,
    pub source_sha256: String,
    pub case_count: usize,
    pub passed_cases: usize,
    pub failed_cases: usize,
    pub evidence_precision: f64,
    pub cases: Vec<EvidenceCaseResult>,
}

pub fn evaluate_extracted_artifact(
    artifact: &Value,
    cases: &[EvidenceCase],
) -> Result<AcquisitionEvaluationReport, String> {
    if cases.is_empty() {
        return Err("At least one evidence evaluation case is required".to_string());
    }
    if cases.len() > 500 {
        return Err("Evidence evaluation is limited to 500 cases".to_string());
    }
    let sections = artifact
        .get("sections")
        .and_then(Value::as_array)
        .ok_or_else(|| "Artifact does not contain extracted sections".to_string())?;
    let source_sha256 = artifact
        .get("source_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| "Artifact does not contain source SHA-256 provenance".to_string())?
        .to_string();

    let mut seen = std::collections::HashSet::new();
    let mut results = Vec::with_capacity(cases.len());
    for case in cases {
        if case.id.trim().is_empty() || !seen.insert(case.id.clone()) {
            return Err("Evidence case IDs must be non-empty and unique".to_string());
        }
        let result = match sections.get(case.section_index) {
            None => EvidenceCaseResult {
                id: case.id.clone(),
                section_index: case.section_index,
                evidence_quote_sha256: hex::encode(sha2::Sha256::digest(
                    case.expected_quote.trim().as_bytes(),
                )),
                passed: false,
                reason: "section_index_not_found".to_string(),
            },
            Some(section) => {
                let text = section.get("text").and_then(Value::as_str).unwrap_or("");
                let quote = case.expected_quote.trim();
                let passed = !quote.is_empty() && text.contains(quote);
                EvidenceCaseResult {
                    id: case.id.clone(),
                    section_index: case.section_index,
                    evidence_quote_sha256: hex::encode(sha2::Sha256::digest(quote.as_bytes())),
                    passed,
                    reason: if passed {
                        "exact_quote_found".to_string()
                    } else {
                        "expected_quote_not_found".to_string()
                    },
                }
            }
        };
        results.push(result);
    }
    let passed_cases = results.iter().filter(|case| case.passed).count();
    let case_count = results.len();
    Ok(AcquisitionEvaluationReport {
        format: "crai-acquisition-evaluation-v1".to_string(),
        source_sha256,
        case_count,
        passed_cases,
        failed_cases: case_count - passed_cases,
        evidence_precision: passed_cases as f64 / case_count as f64,
        cases: results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn evidence_evaluation_checks_exact_section_quotes() {
        let artifact = json!({
            "source_sha256": "abc123",
            "sections": [
                {"text": "Kerberos uses tickets for authentication."},
                {"text": "The KDC issues ticket-granting tickets."}
            ]
        });
        let report = evaluate_extracted_artifact(
            &artifact,
            &[
                EvidenceCase {
                    id: "case-1".to_string(),
                    section_index: 0,
                    expected_quote: "uses tickets".to_string(),
                },
                EvidenceCase {
                    id: "case-2".to_string(),
                    section_index: 1,
                    expected_quote: "missing quote".to_string(),
                },
                EvidenceCase {
                    id: "case-3".to_string(),
                    section_index: 9,
                    expected_quote: "anything".to_string(),
                },
            ],
        )
        .unwrap();
        assert_eq!(report.passed_cases, 1);
        assert_eq!(report.failed_cases, 2);
        assert!((report.evidence_precision - (1.0 / 3.0)).abs() < f64::EPSILON);
    }

    #[test]
    fn evidence_report_records_section_and_quote_fingerprint() {
        let artifact = json!({
            "source_sha256": "source-digest",
            "sections": [{"text": "The KDC issues tickets."}]
        });
        let report = evaluate_extracted_artifact(
            &artifact,
            &[EvidenceCase {
                id: "kdc".to_string(),
                section_index: 0,
                expected_quote: "issues tickets".to_string(),
            }],
        )
        .unwrap();
        assert_eq!(report.cases[0].section_index, 0);
        assert_eq!(
            report.cases[0].evidence_quote_sha256,
            hex::encode(sha2::Sha256::digest(b"issues tickets"))
        );
    }

    #[test]
    fn evidence_evaluation_rejects_duplicate_case_ids() {
        let artifact = json!({
            "source_sha256": "abc123",
            "sections": [{"text": "evidence"}]
        });
        let case = EvidenceCase {
            id: "duplicate".to_string(),
            section_index: 0,
            expected_quote: "evidence".to_string(),
        };
        assert!(evaluate_extracted_artifact(&artifact, &[case.clone(), case]).is_err());
    }
}
