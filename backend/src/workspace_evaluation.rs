use serde::Serialize;
use std::collections::BTreeSet;

use crate::semantic_analysis::analyze_source;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SymbolScore {
    pub expected: usize,
    pub actual: usize,
    pub true_positive: usize,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
}

pub fn score_symbols(expected: &[&str], actual: &[String]) -> SymbolScore {
    let expected_set: BTreeSet<&str> = expected.iter().copied().collect();
    let actual_set: BTreeSet<&str> = actual.iter().map(String::as_str).collect();
    let true_positive = expected_set.intersection(&actual_set).count();
    let precision = if actual_set.is_empty() {
        0.0
    } else {
        true_positive as f64 / actual_set.len() as f64
    };
    let recall = if expected_set.is_empty() {
        1.0
    } else {
        true_positive as f64 / expected_set.len() as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };
    SymbolScore {
        expected: expected_set.len(),
        actual: actual_set.len(),
        true_positive,
        precision,
        recall,
        f1,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DependencyScore {
    pub expected: usize,
    pub actual: usize,
    pub true_positive: usize,
    pub precision: f64,
    pub recall: f64,
    pub f1: f64,
}

pub fn score_dependencies(
    expected: &[(&str, &str, &str, &str)],
    actual: &[(String, String, String, String)],
) -> DependencyScore {
    let expected_set: BTreeSet<(&str, &str, &str, &str)> = expected.iter().copied().collect();
    let actual_set: BTreeSet<(&str, &str, &str, &str)> = actual
        .iter()
        .map(|(path, source, target, kind)| {
            (
                path.as_str(),
                source.as_str(),
                target.as_str(),
                kind.as_str(),
            )
        })
        .collect();
    let true_positive = expected_set.intersection(&actual_set).count();
    let precision = if actual_set.is_empty() {
        0.0
    } else {
        true_positive as f64 / actual_set.len() as f64
    };
    let recall = if expected_set.is_empty() {
        1.0
    } else {
        true_positive as f64 / expected_set.len() as f64
    };
    let f1 = if precision + recall == 0.0 {
        0.0
    } else {
        2.0 * precision * recall / (precision + recall)
    };
    DependencyScore {
        expected: expected_set.len(),
        actual: actual_set.len(),
        true_positive,
        precision,
        recall,
        f1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        path: &'static str,
        source: &'static [u8],
        expected: &'static [&'static str],
    }

    #[test]
    fn language_fixtures_have_measurable_symbol_recall() {
        let fixtures = [
            Fixture { path: "src/lib.rs", source: b"pub fn boot() {} pub struct Engine;", expected: &["boot", "Engine"] },
            Fixture { path: "src/lib.cpp", source: b"namespace audio { struct Mixer {}; int render() { return 1; } }", expected: &["Mixer", "render"] },
            Fixture { path: "src/lib.c", source: b"struct Engine { int state; }; int start(void) { return 0; }", expected: &["Engine", "start"] },
            Fixture { path: "src/engine.py", source: b"class Engine:\n    def run(self):\n        pass\n", expected: &["Engine", "run"] },
            Fixture { path: "shader/main.vert", source: b"void main() { gl_Position = vec4(0.0); }", expected: &["main"] },
            Fixture { path: "shader/main.hlsl", source: b"float4 VSMain(float4 p : POSITION) : SV_POSITION { return p; }", expected: &["VSMain"] },
            Fixture { path: "shader/main.wgsl", source: b"@compute @workgroup_size(1) fn compute_main() {}", expected: &["compute_main"] },
            Fixture { path: "config.json", source: br#"{"runtime": {"model": "local"}}"#, expected: &["runtime", "model"] },
            Fixture { path: "config.toml", source: b"[runtime]\nmodel = \"local\"\n", expected: &["runtime", "model"] },
            Fixture { path: "config.yaml", source: b"runtime:\n  model: local\n", expected: &["runtime"] },
            Fixture { path: "project.xml", source: b"<project><name>CRAI</name></project>", expected: &["project", "name"] },
            Fixture { path: "ui/App.tsx", source: b"export interface Props { label: string; } export const App = (props: Props) => <button>{props.label}</button>;", expected: &["Props", "App"] },
        ];

        let mut total_expected = 0usize;
        let mut total_found = 0usize;
        let mut parse_success = 0usize;
        for fixture in fixtures {
            let analysis = analyze_source(fixture.path, fixture.source)
                .unwrap_or_else(|error| panic!("{}: {error}", fixture.path));
            parse_success += 1;
            let actual: Vec<String> = analysis
                .symbols
                .iter()
                .map(|symbol| symbol.name.clone())
                .collect();
            let score = score_symbols(fixture.expected, &actual);
            total_expected += score.expected;
            total_found += score.true_positive;
            assert!(
                score.recall >= 0.5,
                "{} recall below threshold: {:?}",
                fixture.path,
                score
            );
        }
        assert_eq!(parse_success, 12);
        assert!(total_found as f64 / total_expected as f64 >= 0.75);
    }

    #[test]
    fn dependency_fixtures_score_call_and_module_resolution() {
        let fixtures = [
            ("src/main.c", b"#include \"helper.h\"\nint helper(void) { return 1; } int run(void) { return helper(); }".as_slice()),
            ("src/audio.cpp", b"namespace audio { void helper() {} void render() { helper(); } }".as_slice()),
            ("src/main.py", b"from package.module import Thing\ndef run():\n    helper()\n".as_slice()),
            ("src/lib.rs", b"use crate::audio::helper; mod audio; fn run() { helper(); }".as_slice()),
            ("shaders/main.wgsl", b"fn helper() {} @compute @workgroup_size(1) fn compute_main() { helper(); }".as_slice()),
            ("ui/App.tsx", b"import { Button } from './Button'; export const App = () => <Button onClick={handleClick()} />;".as_slice()),
        ];
        let mut actual = Vec::new();
        for (path, source) in fixtures {
            let analysis = analyze_source(path, source).unwrap();
            actual.extend(
                analysis
                    .dependencies
                    .into_iter()
                    .filter(|dependency| dependency.dependency_kind != "system_include")
                    .map(|dependency| {
                        (
                            path.to_string(),
                            dependency.source_module,
                            dependency.target,
                            dependency.dependency_kind,
                        )
                    }),
            );
        }
        let expected = [
            ("src/main.c", "", "helper.h", "include"),
            ("src/main.c", "run", "helper", "call"),
            ("src/audio.cpp", "audio::render", "helper", "call"),
            ("src/main.py", "", "package.module", "import"),
            ("src/main.py", "run", "helper", "call"),
            ("src/lib.rs", "crate", "audio", "mod"),
            ("src/lib.rs", "crate", "crate::audio::helper", "use"),
            ("src/lib.rs", "crate::run", "helper", "call"),
            ("shaders/main.wgsl", "compute_main", "helper", "call"),
            ("ui/App.tsx", "", "./Button", "import"),
            ("ui/App.tsx", "App", "Button", "call"),
            ("ui/App.tsx", "App", "handleClick", "call"),
        ];
        let score = score_dependencies(&expected, &actual);
        assert!(
            score.recall >= 0.75,
            "dependency recall below threshold: {:?}",
            score
        );
        assert!(
            score.precision >= 0.75,
            "dependency precision below threshold: {:?}",
            score
        );
    }

    #[test]
    fn dependency_scoring_reports_false_positives_and_false_negatives() {
        let expected = [
            ("src/lib.rs", "run", "boot", "call"),
            ("src/lib.rs", "run", "shutdown", "call"),
        ];
        let actual = vec![
            (
                "src/lib.rs".to_string(),
                "run".to_string(),
                "boot".to_string(),
                "call".to_string(),
            ),
            (
                "src/lib.rs".to_string(),
                "run".to_string(),
                "extra".to_string(),
                "call".to_string(),
            ),
        ];
        let score = score_dependencies(&expected, &actual);
        assert_eq!(score.expected, 2);
        assert_eq!(score.actual, 2);
        assert_eq!(score.true_positive, 1);
        assert_eq!(score.precision, 0.5);
        assert_eq!(score.recall, 0.5);
        assert_eq!(score.f1, 0.5);
    }

    #[test]
    fn scoring_deduplicates_expected_and_actual_symbols() {
        let score = score_symbols(&["boot", "boot"], &["boot".into(), "boot".into()]);
        assert_eq!(score.expected, 1);
        assert_eq!(score.actual, 1);
        assert_eq!(score.true_positive, 1);
        assert_eq!(score.precision, 1.0);
        assert_eq!(score.recall, 1.0);
        assert_eq!(score.f1, 1.0);
    }

    #[test]
    fn empty_expected_dependencies_do_not_hide_unexpected_edges() {
        let actual = vec![(
            "src/lib.rs".to_string(),
            "run".to_string(),
            "unexpected".to_string(),
            "call".to_string(),
        )];
        let score = score_dependencies(&[], &actual);
        assert_eq!(score.expected, 0);
        assert_eq!(score.actual, 1);
        assert_eq!(score.precision, 0.0);
        assert_eq!(score.recall, 1.0);
        assert_eq!(score.f1, 0.0);
    }

    #[test]
    fn scoring_handles_perfect_partial_and_empty_sets() {
        let perfect = score_symbols(&["a", "b"], &["a".into(), "b".into()]);
        assert_eq!(perfect.f1, 1.0);
        let partial = score_symbols(&["a", "b"], &["a".into(), "extra".into()]);
        assert_eq!(partial.true_positive, 1);
        assert_eq!(partial.precision, 0.5);
        assert_eq!(partial.recall, 0.5);
        assert_eq!(score_symbols(&[], &[]).f1, 0.0);
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct WorkspaceEvaluationCase {
    pub id: String,
    pub path: String,
    pub source: String,
    #[serde(default)]
    pub expected_symbols: Vec<String>,
    #[serde(default)]
    pub expected_dependencies: Vec<WorkspaceExpectedDependency>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct WorkspaceExpectedDependency {
    pub source_module: String,
    pub target: String,
    pub dependency_kind: String,
}

#[derive(Debug, serde::Deserialize)]
pub struct WorkspaceEvaluationRequest {
    pub dataset_name: String,
    pub cases: Vec<WorkspaceEvaluationCase>,
}

pub async fn run_workspace_evaluation(
    axum::extract::State(_state): axum::extract::State<std::sync::Arc<crate::AppState>>,
    axum::Json(request): axum::Json<WorkspaceEvaluationRequest>,
) -> Result<axum::Json<serde_json::Value>, (axum::http::StatusCode, axum::Json<serde_json::Value>)>
{
    use axum::http::StatusCode;
    use serde_json::json;
    if request.dataset_name.trim().is_empty()
        || request.dataset_name.len() > 128
        || request.cases.is_empty()
        || request.cases.len() > 100
    {
        return Err((
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error":"dataset_name and 1-100 cases are required"})),
        ));
    }
    let total_bytes: usize = request.cases.iter().map(|case| case.source.len()).sum();
    if total_bytes > 10 * 1024 * 1024
        || request.cases.iter().any(|case| {
            case.id.trim().is_empty()
                || case.id.len() > 128
                || case.path.trim().is_empty()
                || case.path.len() > 1024
                || case.source.is_empty()
                || case.source.len() > 1024 * 1024
        })
    {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            axum::Json(
                json!({"error":"case fields or total source size exceed evaluation limits"}),
            ),
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    if request
        .cases
        .iter()
        .any(|case| !ids.insert(case.id.as_str()))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error":"case IDs must be unique"})),
        ));
    }

    let mut case_results = Vec::new();
    let mut expected_symbols = Vec::<String>::new();
    let mut actual_symbols = Vec::<String>::new();
    let mut expected_dependencies = Vec::<(String, String, String, String)>::new();
    let mut actual_dependencies = Vec::<(String, String, String, String)>::new();
    let mut parse_failures = 0usize;
    for case in &request.cases {
        match analyze_source(&case.path, case.source.as_bytes()) {
            Ok(analysis) => {
                let symbols: Vec<String> = analysis
                    .symbols
                    .iter()
                    .map(|symbol| symbol.name.clone())
                    .collect();
                let dependencies: Vec<(String, String, String, String)> = analysis
                    .dependencies
                    .iter()
                    .filter(|dependency| dependency.dependency_kind != "system_include")
                    .map(|dependency| {
                        (
                            case.path.clone(),
                            dependency.source_module.clone(),
                            dependency.target.clone(),
                            dependency.dependency_kind.clone(),
                        )
                    })
                    .collect();
                expected_symbols.extend(case.expected_symbols.iter().cloned());
                actual_symbols.extend(symbols.iter().cloned());
                expected_dependencies.extend(case.expected_dependencies.iter().map(|dependency| {
                    (
                        case.path.clone(),
                        dependency.source_module.clone(),
                        dependency.target.clone(),
                        dependency.dependency_kind.clone(),
                    )
                }));
                actual_dependencies.extend(dependencies.iter().cloned());
                case_results.push(json!({"id":case.id,"path":case.path,"status":"parsed",
                    "expected_symbol_count":case.expected_symbols.len(),"actual_symbol_count":symbols.len(),
                    "expected_dependency_count":case.expected_dependencies.len(),"actual_dependency_count":dependencies.len()}));
            }
            Err(error) => {
                parse_failures += 1;
                case_results.push(json!({"id":case.id,"path":case.path,"status":"parse_failed","error":error.to_string()}));
            }
        }
    }
    let expected_symbol_refs: Vec<&str> = expected_symbols.iter().map(String::as_str).collect();
    let symbol_score = score_symbols(&expected_symbol_refs, &actual_symbols);
    let expected_dependency_refs: Vec<(&str, &str, &str, &str)> = expected_dependencies
        .iter()
        .map(|(path, module, target, kind)| {
            (
                path.as_str(),
                module.as_str(),
                target.as_str(),
                kind.as_str(),
            )
        })
        .collect();
    let dependency_score = score_dependencies(&expected_dependency_refs, &actual_dependencies);
    let passed = parse_failures == 0
        && symbol_score.recall >= 0.75
        && dependency_score.recall >= 0.75
        && symbol_score.precision >= 0.75
        && dependency_score.precision >= 0.75;
    Ok(axum::Json(json!({
        "report_version":1,"dataset_name":request.dataset_name,
        "status":if passed {"passed"} else {"needs_review"},
        "summary":{"case_count":request.cases.len(),"parse_failures":parse_failures,
            "total_source_bytes":total_bytes},
        "metrics":{"symbols":symbol_score,"dependencies":dependency_score},
        "thresholds":{"minimum_precision":0.75,"minimum_recall":0.75},
        "cases":case_results,
        "limitations":["This endpoint evaluates syntax extraction on supplied fixtures, not compiler-grade resolution.",
            "A parse failure contributes no extracted symbols or dependencies.",
            "Thresholds are fixed for this report version; maintain a versioned labeled dataset for regression comparisons."]
    })))
}
