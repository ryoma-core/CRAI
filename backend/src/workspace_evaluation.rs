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
    let precision = if actual_set.is_empty() { 0.0 } else { true_positive as f64 / actual_set.len() as f64 };
    let recall = if expected_set.is_empty() { 1.0 } else { true_positive as f64 / expected_set.len() as f64 };
    let f1 = if precision + recall == 0.0 { 0.0 } else { 2.0 * precision * recall / (precision + recall) };
    SymbolScore { expected: expected_set.len(), actual: actual_set.len(), true_positive, precision, recall, f1 }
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
        .map(|(path, source, target, kind)| (path.as_str(), source.as_str(), target.as_str(), kind.as_str()))
        .collect();
    let true_positive = expected_set.intersection(&actual_set).count();
    let precision = if actual_set.is_empty() { 0.0 } else { true_positive as f64 / actual_set.len() as f64 };
    let recall = if expected_set.is_empty() { 1.0 } else { true_positive as f64 / expected_set.len() as f64 };
    let f1 = if precision + recall == 0.0 { 0.0 } else { 2.0 * precision * recall / (precision + recall) };
    DependencyScore { expected: expected_set.len(), actual: actual_set.len(), true_positive, precision, recall, f1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture { path: &'static str, source: &'static [u8], expected: &'static [&'static str] }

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
        ];

        let mut total_expected = 0usize;
        let mut total_found = 0usize;
        let mut parse_success = 0usize;
        for fixture in fixtures {
            let analysis = analyze_source(fixture.path, fixture.source).unwrap_or_else(|error| panic!("{}: {error}", fixture.path));
            parse_success += 1;
            let actual: Vec<String> = analysis.symbols.iter().map(|symbol| symbol.name.clone()).collect();
            let score = score_symbols(fixture.expected, &actual);
            total_expected += score.expected;
            total_found += score.true_positive;
            assert!(score.recall >= 0.5, "{} recall below threshold: {:?}", fixture.path, score);
        }
        assert_eq!(parse_success, 11);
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
        ];
        let mut actual = Vec::new();
        for (path, source) in fixtures {
            let analysis = analyze_source(path, source).unwrap();
            actual.extend(analysis.dependencies.into_iter().filter(|dependency| dependency.dependency_kind != "system_include").map(|dependency| (
                path.to_string(),
                dependency.source_module,
                dependency.target,
                dependency.dependency_kind,
            )));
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
        ];
        let score = score_dependencies(&expected, &actual);
        assert!(score.recall >= 0.75, "dependency recall below threshold: {:?}", score);
        assert!(score.precision >= 0.75, "dependency precision below threshold: {:?}", score);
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
