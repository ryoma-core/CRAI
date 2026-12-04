use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct DomainCheck {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub expression: Option<String>,
    #[serde(default)]
    pub assertion: Option<String>,
    #[serde(default)]
    pub tolerance: Option<f64>,
    #[serde(default)]
    pub input_value: Option<f64>,
    #[serde(default)]
    pub input_unit: Option<String>,
    #[serde(default)]
    pub output_unit: Option<String>,
    #[serde(default)]
    pub config_requirements: Vec<ConfigRequirement>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub expected_output: Option<String>,
    #[serde(default)]
    pub expected_exit_code: Option<i32>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConfigRequirement {
    pub key: String,
    pub value: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct DomainCheckResult {
    pub check_id: String,
    pub kind: String,
    pub status: String,
    pub expected_value: Option<f64>,
    pub observed_value: Option<f64>,
    pub detail: String,
}
/// Deterministic verifier kinds implemented by this build. This registry is the
/// source of truth for coverage reporting; an absent kind is never treated as passed.
pub const fn supported_check_kinds() -> &'static [&'static str] {
    &[
        "arithmetic",
        "unit_conversion",
        "configuration",
        "code_compilation",
        "code_execution",
    ]
}

pub fn coverage_catalog() -> serde_json::Value {
    serde_json::json!({
        "schema_version": 1,
        "supported_kinds": supported_check_kinds(),
        "unsupported_policy": "reject_dataset_check",
        "unavailable_policy": "count_as_unavailable_not_passed",
        "limitations": [
            "Arithmetic checks evaluate bounded expressions, not arbitrary symbolic mathematics.",
            "Unit conversion supports only the unit table implemented by convert_unit.",
            "Configuration checks validate declared key/value pairs, not platform-wide configuration semantics.",
            "Code checks depend on an available isolated sandbox and language toolchain.",
            "No verifier kind proves general factual or semantic correctness."
        ]
    })
}

pub fn evaluate(checks: &[DomainCheck], answer: &str) -> Result<Vec<DomainCheckResult>, String> {
    if checks.len() > 64 {
        return Err("A case may contain at most 64 deterministic domain checks".into());
    }
    let mut seen = std::collections::HashSet::new();
    let mut output = Vec::with_capacity(checks.len());
    for check in checks {
        if check
            .tolerance
            .is_some_and(|value| !value.is_finite() || value < 0.0 || value > 1_000_000.0)
        {
            return Err(format!(
                "Domain check {} has an invalid numeric tolerance",
                check.id
            ));
        }
        if check.id.trim().is_empty() || check.id.len() > 128 || !seen.insert(check.id.trim()) {
            return Err("Domain check IDs must be non-empty, unique and at most 128 bytes".into());
        }
        if check
            .expression
            .as_ref()
            .is_some_and(|value| value.len() > 512)
            || check
                .assertion
                .as_ref()
                .is_some_and(|value| value.len() > 1024)
            || check
                .input_unit
                .as_ref()
                .is_some_and(|value| value.len() > 32)
            || check
                .output_unit
                .as_ref()
                .is_some_and(|value| value.len() > 32)
            || check
                .language
                .as_ref()
                .is_some_and(|value| value.len() > 32)
            || check.config_requirements.len() > 64
            || check.config_requirements.iter().any(|pair| {
                pair.key.trim().is_empty() || pair.key.len() > 512 || pair.value.len() > 512
            })
        {
            return Err(format!(
                "Domain check {} exceeds a supported field limit",
                check.id
            ));
        }
        output.push(match check.kind.as_str() {
            "arithmetic" => verify_arithmetic(check, answer)?,
            "unit_conversion" => verify_unit_conversion(check, answer)?,
            "configuration" => verify_configuration(check, answer)?,
            "code_compilation" => verify_code_compilation(check, answer)?,
            "code_execution" => verify_code_execution(check, answer)?,
            other => {
                return Err(format!(
                    "Unsupported deterministic domain check kind: {other}"
                ))
            }
        });
    }
    Ok(output)
}
fn result(
    c: &DomainCheck,
    status: &str,
    expected: Option<f64>,
    observed: Option<f64>,
    detail: impl Into<String>,
) -> DomainCheckResult {
    DomainCheckResult {
        check_id: c.id.clone(),
        kind: c.kind.clone(),
        status: status.into(),
        expected_value: expected,
        observed_value: observed,
        detail: detail.into(),
    }
}
fn assertion_scope<'a>(check: &DomainCheck, answer: &'a str) -> Option<&'a str> {
    let Some(assertion) = check
        .assertion
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    else {
        return Some(answer);
    };
    let position = answer.char_indices().find_map(|(index, _)| {
        let tail = &answer[index..];
        let prefix = tail
            .chars()
            .take(assertion.chars().count())
            .collect::<String>();
        prefix.eq_ignore_ascii_case(assertion).then_some(index)
    })?;
    let scoped = &answer[position..];
    let end = scoped.find('\n').unwrap_or(scoped.len());
    Some(&scoped[..end])
}

fn verify_arithmetic(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let expression = c
        .expression
        .as_deref()
        .ok_or_else(|| format!("Arithmetic check {} requires expression", c.id))?;
    let expected = ArithmeticParser::new(expression)
        .parse()
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            format!(
                "Arithmetic check {} has an invalid expression or non-finite result",
                c.id
            )
        })?;
    let scope = assertion_scope(c, answer);
    let observed =
        scope.and_then(|text| find_numeric_answer(text, expected, c.tolerance.unwrap_or(1e-9)));
    Ok(result(
        c,
        if observed.is_some() {
            "passed"
        } else {
            "failed"
        },
        Some(expected),
        observed,
        if observed.is_some() {
            "The answer contains the independently computed arithmetic result."
        } else {
            "The answer does not contain the independently computed arithmetic result."
        },
    ))
}
fn verify_unit_conversion(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let value = c
        .input_value
        .ok_or_else(|| format!("Unit conversion {} requires input_value", c.id))?;
    let from = c
        .input_unit
        .as_deref()
        .ok_or_else(|| format!("Unit conversion {} requires input_unit", c.id))?;
    let to = c
        .output_unit
        .as_deref()
        .ok_or_else(|| format!("Unit conversion {} requires output_unit", c.id))?;
    if !value.is_finite() {
        return Err(format!(
            "Unit conversion {} requires a finite input value",
            c.id
        ));
    }
    let expected = convert_unit(value, from, to)
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            format!(
                "Unit conversion {} uses unsupported or incompatible units",
                c.id
            )
        })?;
    let scope = assertion_scope(c, answer).unwrap_or("");
    let target_unit = canonical_unit(to);
    let unit_present = scope
        .to_lowercase()
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '°'))
        .any(|token| canonical_unit(token) == target_unit);
    let observed = find_numeric_answer(
        scope,
        expected,
        c.tolerance
            .unwrap_or_else(|| (expected.abs() * 0.001).max(1e-9)),
    );
    let passed = unit_present && observed.is_some();
    Ok(result(
        c,
        if passed { "passed" } else { "failed" },
        Some(expected),
        observed,
        if passed {
            "The converted value and target unit are both present."
        } else {
            "The answer must contain both the independently converted value and target unit."
        },
    ))
}
fn verify_configuration(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    if c.config_requirements.is_empty() {
        return Err(format!(
            "Configuration check {} requires config_requirements",
            c.id
        ));
    }
    let mut observed = std::collections::HashMap::new();
    for line in answer.lines() {
        let trimmed = line
            .trim()
            .trim_start_matches("- ")
            .trim()
            .trim_matches(|ch| ch == ',' || ch == '{' || ch == '}');
        if let Some((key, value)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':')) {
            let key = key
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_lowercase();
            let value = value
                .trim()
                .trim_end_matches(',')
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_lowercase();
            if !key.is_empty() {
                observed.insert(key, value);
            }
        }
    }
    let missing = c
        .config_requirements
        .iter()
        .filter(|pair| {
            let key = pair.key.to_lowercase();
            let expected = pair
                .value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_lowercase();
            pair.key.trim().is_empty()
                || observed.get(&key).map(String::as_str) != Some(expected.as_str())
        })
        .map(|pair| pair.key.clone())
        .collect::<Vec<_>>();
    if missing.is_empty() {
        Ok(result(
            c,
            "passed",
            None,
            None,
            "All required configuration key/value pairs are present.",
        ))
    } else {
        Ok(result(
            c,
            "failed",
            None,
            None,
            format!(
                "Missing or incorrect configuration keys: {}",
                missing.join(", ")
            ),
        ))
    }
}
fn extract_code_block<'a>(
    check: &'a DomainCheck,
    answer: &'a str,
) -> Result<Option<(&'a str, &'a str)>, String> {
    let language = check
        .language
        .as_deref()
        .ok_or_else(|| format!("Code check {} requires language", check.id))?;
    let tick = char::from(96);
    let fence = format!("{tick}{tick}{tick}{language}");
    let Some(start) = answer.char_indices().find_map(|(index, _)| {
        let prefix = answer[index..]
            .chars()
            .take(fence.chars().count())
            .collect::<String>();
        prefix.eq_ignore_ascii_case(&fence).then_some(index)
    }) else {
        return Ok(None);
    };
    let code_start = answer[start..]
        .find('\n')
        .map(|offset| start + offset + 1)
        .ok_or_else(|| format!("Code block {} has no body", check.id))?;
    let close = format!("{tick}{tick}{tick}");
    let code_end = answer[code_start..]
        .find(&close)
        .map(|offset| code_start + offset)
        .ok_or_else(|| format!("Code block {} is not closed", check.id))?;
    if code_end - code_start > 64 * 1024 {
        return Err(format!(
            "Code block {} exceeds the 64 KiB sandbox limit",
            check.id
        ));
    }
    Ok(Some((language, &answer[code_start..code_end])))
}

fn verify_code_compilation(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let Some((language, code)) = extract_code_block(c, answer)? else {
        return Ok(result(
            c,
            "failed",
            None,
            None,
            "No fenced code block for the requested language was found.",
        ));
    };
    match run_in_sandbox(language, code, false) {
        Ok((0, _, detail)) => Ok(result(c, "passed", None, None, detail)),
        Ok((127, _, detail)) => Ok(result(
            c,
            "unavailable",
            None,
            None,
            format!("Compiler executable is missing in sandbox: {detail}"),
        )),
        Ok((code, _, detail)) => Ok(result(
            c,
            "failed",
            None,
            None,
            format!("Compiler exited with {code}: {detail}"),
        )),
        Err(SandboxFailure::Unavailable(detail)) => {
            Ok(result(c, "unavailable", None, None, detail))
        }
        Err(SandboxFailure::TimedOut) => Ok(result(
            c,
            "timeout",
            None,
            None,
            "Sandboxed syntax compilation exceeded its wall-clock deadline.",
        )),
    }
}

fn verify_code_execution(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let expected_output = c
        .expected_output
        .as_deref()
        .ok_or_else(|| format!("Code execution check {} requires expected_output", c.id))?;
    if expected_output.len() > 16 * 1024 || c.expected_exit_code.is_some_and(|code| code < 0) {
        return Err(format!(
            "Code execution check {} has invalid expected output or exit code",
            c.id
        ));
    }
    let Some((language, code)) = extract_code_block(c, answer)? else {
        return Ok(result(
            c,
            "failed",
            None,
            None,
            "No fenced code block for the requested language was found.",
        ));
    };
    match run_in_sandbox(language, code, true) {
        Ok((127, _, detail)) => Ok(result(
            c,
            "unavailable",
            None,
            None,
            format!("Execution runtime is missing in sandbox: {detail}"),
        )),
        Ok((exit_code, stdout, detail)) => {
            let expected_exit = c.expected_exit_code.unwrap_or(0);
            let output_matches = stdout.trim() == expected_output.trim();
            let passed = exit_code == expected_exit && output_matches;
            Ok(result(c, if passed {"passed"} else {"failed"}, None, None,
                format!("exit_code={exit_code}; expected_exit_code={expected_exit}; stdout_matches_expected={output_matches}; {detail}")))
        }
        Err(SandboxFailure::Unavailable(detail)) => {
            Ok(result(c, "unavailable", None, None, detail))
        }
        Err(SandboxFailure::TimedOut) => Ok(result(
            c,
            "timeout",
            None,
            None,
            "Sandboxed code execution exceeded its wall-clock deadline.",
        )),
    }
}

enum SandboxFailure {
    Unavailable(String),
    TimedOut,
}

fn run_in_sandbox(
    language: &str,
    code: &str,
    execute: bool,
) -> Result<(i32, String, String), SandboxFailure> {
    if cfg!(target_os = "linux") {
        match run_in_bubblewrap(language, code, execute) {
            Ok((127, _, detail)) => run_in_docker(language, code, execute).map_err(|error| match error {
                SandboxFailure::Unavailable(docker_detail) => SandboxFailure::Unavailable(format!("Bubblewrap unavailable ({detail}); Docker fallback unavailable ({docker_detail})")),
                other => other,
            }),
            Err(SandboxFailure::Unavailable(detail)) => run_in_docker(language, code, execute).map_err(|error| match error {
                SandboxFailure::Unavailable(docker_detail) => SandboxFailure::Unavailable(format!("Bubblewrap unavailable ({detail}); Docker fallback unavailable ({docker_detail})")),
                other => other,
            }),
            result => result,
        }
    } else {
        Err(SandboxFailure::Unavailable(
            "Windows-native isolated code execution is not configured; refusing to execute generated code on the backend host".into(),
        ))
    }
}

fn read_bounded<R: std::io::Read>(mut reader: R, limit: usize) -> (Vec<u8>, bool) {
    let mut output = Vec::with_capacity(limit);
    let mut truncated = false;
    let mut buffer = [0u8; 4096];
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(_) => break,
        };
        let remaining = limit.saturating_sub(output.len());
        if remaining > 0 {
            output.extend_from_slice(&buffer[..count.min(remaining)]);
        }
        if count > remaining {
            truncated = true;
        }
    }
    (output, truncated)
}

fn run_bounded_command(
    command: &mut std::process::Child,
    timeout: std::time::Duration,
) -> Result<Option<std::process::ExitStatus>, SandboxFailure> {
    use std::thread;
    use std::time::Instant;
    let started = Instant::now();
    loop {
        match command.try_wait() {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) if started.elapsed() < timeout => {
                thread::sleep(std::time::Duration::from_millis(25))
            }
            Ok(None) => {
                let _ = command.kill();
                let _ = command.wait();
                return Ok(None);
            }
            Err(error) => {
                let _ = command.kill();
                let _ = command.wait();
                return Err(SandboxFailure::Unavailable(format!(
                    "Sandbox process wait failed: {error}"
                )));
            }
        }
    }
}

fn best_effort_docker_cleanup(docker: &str, container_name: &str) {
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};
    if let Ok(mut child) = Command::new(docker)
        .args(["kill", container_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn run_in_docker(
    language: &str,
    code: &str,
    execute: bool,
) -> Result<(i32, String, String), SandboxFailure> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::Duration;
    let (extension, default_image, script): (&str, &str, &str) = match language
        .to_ascii_lowercase()
        .as_str()
    {
        "rust" | "rs" => (
            "rs",
            "rust:1.88-bookworm",
            if execute {
                "cat > /work/snippet.rs && rustc --crate-type bin --edition=2021 /work/snippet.rs -o /work/program && /work/program"
            } else {
                "cat > /work/snippet.rs && rustc --crate-type lib --emit metadata --edition=2021 /work/snippet.rs -o /work/snippet.rmeta"
            },
        ),
        "cpp" | "c++" | "cxx" => (
            "cpp",
            "gcc:14-bookworm",
            if execute {
                "cat > /work/snippet.cpp && c++ -std=c++20 /work/snippet.cpp -o /work/program && /work/program"
            } else {
                "cat > /work/snippet.cpp && c++ -std=c++20 -fsyntax-only /work/snippet.cpp"
            },
        ),
        "python" | "py" => (
            "py",
            "python:3.13-slim",
            if execute {
                "cat > /work/snippet.py && python3 /work/snippet.py"
            } else {
                "cat > /work/snippet.py && python3 -m py_compile /work/snippet.py"
            },
        ),
        "javascript" | "js" => (
            "js",
            "node:26-slim",
            if execute {
                "cat > /work/snippet.js && node /work/snippet.js"
            } else {
                "cat > /work/snippet.js && node --check /work/snippet.js"
            },
        ),
        _ => {
            return Err(SandboxFailure::Unavailable(format!(
                "No Docker sandbox adapter exists for {language}."
            )))
        }
    };
    let image_variable = format!(
        "CRAI_ANSWER_DOCKER_IMAGE_{}",
        match extension {
            "rs" => "RUST",
            "cpp" => "CPP",
            "py" => "PYTHON",
            "js" => "JAVASCRIPT",
            _ => "UNKNOWN",
        }
    );
    let image = std::env::var(&image_variable).unwrap_or_else(|_| default_image.to_string());
    let docker = std::env::var("CRAI_ANSWER_DOCKER").unwrap_or_else(|_| "docker".into());
    let container_name = format!("crai-answer-{}", uuid::Uuid::new_v4().simple());
    let mut command = Command::new(&docker);
    command
        .args(["run", "--rm", "--pull=never", "--name"])
        .arg(&container_name)
        .args([
            "--network",
            "none",
            "--read-only",
            "--memory",
            "512m",
            "--cpus",
            "1",
            "--pids-limit",
            "32",
            "--user",
            "65534:65534",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,noexec,size=16m,mode=1777",
            "--tmpfs",
            "/work:rw,nosuid,nodev,exec,size=16m,mode=1777",
            "--workdir",
            "/work",
            "--env",
            "HOME=/tmp",
            "--env",
            "TMPDIR=/tmp",
            "--ulimit",
            "cpu=5:5",
            "--ulimit",
            "fsize=10485760:10485760",
            "--ulimit",
            "nofile=64:64",
            "--ulimit",
            "nproc=32:32",
            "--ulimit",
            "stack=16777216:16777216",
            "--ulimit",
            "core=0:0",
            "--entrypoint",
            "/bin/sh",
        ])
        .arg(&image)
        .args(["-c", script]);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            SandboxFailure::Unavailable(format!("Docker CLI could not start: {error}"))
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| SandboxFailure::Unavailable("Docker stdout pipe unavailable".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| SandboxFailure::Unavailable("Docker stderr pipe unavailable".into()))?;
    let stdout_reader = thread::spawn(move || read_bounded(stdout, 16 * 1024));
    let stderr_reader = thread::spawn(move || read_bounded(stderr, 4 * 1024));
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(error) = stdin.write_all(code.as_bytes()) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            best_effort_docker_cleanup(&docker, &container_name);
            return Err(SandboxFailure::Unavailable(format!(
                "Docker sandbox input transfer failed: {error}"
            )));
        }
    }
    let status = match run_bounded_command(&mut child, Duration::from_secs(20)) {
        Ok(status) => status,
        Err(error) => {
            best_effort_docker_cleanup(&docker, &container_name);
            return Err(error);
        }
    };
    if status.is_none() {
        best_effort_docker_cleanup(&docker, &container_name);
    }
    let (stdout, stdout_truncated) = stdout_reader.join().unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_reader.join().unwrap_or_default();
    let mut stdout = String::from_utf8_lossy(&stdout).into_owned();
    let mut stderr = String::from_utf8_lossy(&stderr).into_owned();
    if stdout_truncated {
        stdout.push('\0');
    }
    if stderr_truncated {
        stderr.push_str(" [stderr truncated]");
    }
    let Some(status) = status else {
        return Err(SandboxFailure::TimedOut);
    };
    let exit_code = status.code().unwrap_or(-1);
    if exit_code == 125
        && (stderr.contains("No such image")
            || stderr.contains("pull access denied")
            || stderr.contains("Cannot connect to the Docker daemon")
            || stderr.contains("error during connect")
            || stderr.contains("Docker daemon"))
    {
        return Err(SandboxFailure::Unavailable(format!(
            "Docker sandbox image/runtime unavailable: {}",
            stderr.trim()
        )));
    }
    Ok((exit_code, stdout, stderr))
}

fn run_in_bubblewrap(
    language: &str,
    code: &str,
    execute: bool,
) -> Result<(i32, String, String), SandboxFailure> {
    use std::fs::{self, File};
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};
    let (extension, script): (&str, &str) = match language.to_ascii_lowercase().as_str() {
        "rust" | "rs" => (
            "rs",
            if execute {
                "rustc --crate-type bin --edition=2021 /work/snippet.rs -o /work/program && /work/program"
            } else {
                "rustc --crate-type lib --emit metadata --edition=2021 /work/snippet.rs -o /work/snippet.rmeta"
            },
        ),
        "cpp" | "c++" | "cxx" => (
            "cpp",
            if execute {
                "c++ -std=c++20 /work/snippet.cpp -o /work/program && /work/program"
            } else {
                "c++ -std=c++20 -fsyntax-only /work/snippet.cpp"
            },
        ),
        "python" | "py" => (
            "py",
            if execute {
                "python3 /work/snippet.py"
            } else {
                "python3 -m py_compile /work/snippet.py"
            },
        ),
        "javascript" | "js" => (
            "js",
            if execute {
                "node /work/snippet.js"
            } else {
                "node --check /work/snippet.js"
            },
        ),
        _ => {
            return Err(SandboxFailure::Unavailable(format!(
                "No sandbox command adapter exists for {language}."
            )))
        }
    };
    if !cfg!(target_os = "linux") {
        return Err(SandboxFailure::Unavailable("Bubblewrap code sandbox is available only on Linux; no platform sandbox is configured.".into()));
    }
    let bwrap = std::env::var("CRAI_ANSWER_BWRAP").unwrap_or_else(|_| "bwrap".into());
    let prlimit =
        std::env::var("CRAI_ANSWER_PRLIMIT").unwrap_or_else(|_| "/usr/bin/prlimit".into());
    if !Path::new(&prlimit).exists() {
        return Err(SandboxFailure::Unavailable(format!(
            "Resource limiter {prlimit} is not installed."
        )));
    }
    let toolchain = std::env::var("CRAI_ANSWER_TOOLCHAIN_DIR")
        .ok()
        .filter(|path| Path::new(path).is_dir());
    let root = std::env::temp_dir().join(format!("crai-answer-sandbox-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).map_err(|error| {
        SandboxFailure::Unavailable(format!("Cannot create sandbox workspace: {error}"))
    })?;
    let source = root.join(format!("snippet.{extension}"));
    let stdout_path = root.join("stdout.log");
    let stderr_path = root.join("stderr.log");
    if let Err(error) = fs::write(&source, code) {
        let _ = fs::remove_dir_all(&root);
        return Err(SandboxFailure::Unavailable(format!(
            "Cannot write sandbox input: {error}"
        )));
    }
    let stdout = match File::create(&stdout_path) {
        Ok(file) => file,
        Err(error) => {
            let _ = fs::remove_dir_all(&root);
            return Err(SandboxFailure::Unavailable(error.to_string()));
        }
    };
    let stderr = match File::create(&stderr_path) {
        Ok(file) => file,
        Err(error) => {
            let _ = fs::remove_dir_all(&root);
            return Err(SandboxFailure::Unavailable(error.to_string()));
        }
    };
    let mut command = Command::new(&bwrap);
    command.args([
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--ro-bind",
        "/usr",
        "/usr",
    ]);
    for path in ["/bin", "/lib", "/lib64"] {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
    command.args([
        "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--dir", "/work",
    ]);
    if let Some(path) = toolchain.as_deref() {
        command.args(["--ro-bind", path, "/toolchain"]);
    }
    command.args(["--bind"]).arg(&root).args([
        "/work",
        "--chdir",
        "/work",
        "--clearenv",
        "--setenv",
        "PATH",
        if toolchain.is_some() {
            "/toolchain/bin:/usr/local/bin:/usr/bin:/bin"
        } else {
            "/usr/local/bin:/usr/bin:/bin"
        },
        "--setenv",
        "HOME",
        "/tmp",
        "--setenv",
        "TMPDIR",
        "/tmp",
        "--",
    ]);
    command
        .arg(&prlimit)
        .args([
            "--as=536870912",
            "--cpu=5",
            "--nproc=32",
            "--nofile=64",
            "--fsize=10485760",
            "--stack=16777216",
            "--core=0",
            "--",
        ])
        .arg("/bin/sh")
        .arg("-c")
        .arg(script);
    let spawn = command
        .current_dir(&root)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn();
    let mut child = match spawn {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_dir_all(&root);
            return Err(SandboxFailure::Unavailable(format!(
                "Could not start isolated sandbox {bwrap}: {error}"
            )));
        }
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() < Duration::from_secs(12) => {
                thread::sleep(Duration::from_millis(25))
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = fs::remove_dir_all(&root);
                return Err(SandboxFailure::Unavailable(format!(
                    "Sandbox process wait failed: {error}"
                )));
            }
        }
    };
    let stdout_truncated = fs::metadata(&stdout_path)
        .map(|metadata| metadata.len() > 16 * 1024)
        .unwrap_or(false);
    let stderr_truncated = fs::metadata(&stderr_path)
        .map(|metadata| metadata.len() > 4 * 1024)
        .unwrap_or(false);
    let stdout_bytes = fs::read(&stdout_path).unwrap_or_default();
    let stderr_bytes = fs::read(&stderr_path).unwrap_or_default();
    let mut stdout_text =
        String::from_utf8_lossy(&stdout_bytes[..stdout_bytes.len().min(16 * 1024)]).into_owned();
    let mut stderr_text =
        String::from_utf8_lossy(&stderr_bytes[..stderr_bytes.len().min(4 * 1024)]).into_owned();
    if stdout_truncated {
        stdout_text.push('\0');
    }
    if stderr_truncated {
        stderr_text.push_str(" [stderr truncated]");
    }
    let _ = fs::remove_dir_all(&root);
    let Some(status) = status else {
        return Err(SandboxFailure::TimedOut);
    };
    let exit_code = status.code().unwrap_or(-1);
    if !status.success()
        && (stderr_text.contains("No permissions to create a new namespace")
            || stderr_text.contains("setting up uid map")
            || stderr_text.trim_start().starts_with("bwrap:"))
    {
        return Err(SandboxFailure::Unavailable(format!(
            "Bubblewrap cannot initialize user namespaces: {stderr_text}"
        )));
    }
    Ok((exit_code, stdout_text, stderr_text))
}

fn find_numeric_answer(answer: &str, expected: f64, tolerance: f64) -> Option<f64> {
    let mut token = String::new();
    let mut values = Vec::new();
    let mut sanitized = String::with_capacity(answer.len());
    let mut rest = answer;
    while let Some(position) = rest.find("[K") {
        sanitized.push_str(&rest[..position]);
        let after = &rest[position + 2..];
        if let Some(close) = after.find(']') {
            let digits = &after[..close];
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                rest = &after[close + 1..];
                continue;
            }
        }
        sanitized.push_str("[K");
        rest = after;
    }
    sanitized.push_str(rest);
    for ch in sanitized.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || matches!(ch, '.' | ',' | '-' | '+' | '%') {
            token.push(ch);
        } else if !token.is_empty() {
            let normalized = token.trim_end_matches('.');
            let percent = normalized.ends_with('%');
            let numeric = normalized
                .trim_end_matches('%')
                .replace(',', "")
                .to_string();
            if let Some(mut value) = numeric
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
            {
                if percent {
                    value /= 100.0;
                }
                values.push(value);
            }
            token.clear();
        }
    }
    values
        .into_iter()
        .find(|v| (v - expected).abs() <= tolerance)
}
fn canonical_unit(name: &str) -> &'static str {
    match name.trim().to_ascii_lowercase().as_str() {
        "m" | "meter" | "meters" => "meter",
        "km" | "kilometer" | "kilometers" => "kilometer",
        "cm" | "centimeter" | "centimeters" => "centimeter",
        "mm" | "millimeter" | "millimeters" => "millimeter",
        "in" | "inch" | "inches" => "inch",
        "ft" | "foot" | "feet" => "foot",
        "g" | "gram" | "grams" => "gram",
        "kg" | "kilogram" | "kilograms" => "kilogram",
        "lb" | "lbs" | "pound" | "pounds" => "pound",
        "ms" | "millisecond" | "milliseconds" => "millisecond",
        "s" | "sec" | "second" | "seconds" => "second",
        "min" | "minute" | "minutes" => "minute",
        "h" | "hr" | "hour" | "hours" => "hour",
        "c" | "°c" | "celsius" => "celsius",
        "f" | "°f" | "fahrenheit" => "fahrenheit",
        "k" | "kelvin" => "kelvin",
        _ => "",
    }
}

fn convert_unit(value: f64, from: &str, to: &str) -> Option<f64> {
    let unit = |name: &str| -> Option<(&'static str, f64, f64)> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "m" | "meter" | "meters" => ("length", 1.0, 0.0),
            "km" | "kilometer" | "kilometers" => ("length", 1000.0, 0.0),
            "cm" | "centimeter" | "centimeters" => ("length", 0.01, 0.0),
            "mm" | "millimeter" | "millimeters" => ("length", 0.001, 0.0),
            "in" | "inch" | "inches" => ("length", 0.0254, 0.0),
            "ft" | "foot" | "feet" => ("length", 0.3048, 0.0),
            "g" | "gram" | "grams" => ("mass", 0.001, 0.0),
            "kg" | "kilogram" | "kilograms" => ("mass", 1.0, 0.0),
            "lb" | "lbs" | "pound" | "pounds" => ("mass", 0.45359237, 0.0),
            "ms" | "millisecond" | "milliseconds" => ("time", 0.001, 0.0),
            "s" | "sec" | "second" | "seconds" => ("time", 1.0, 0.0),
            "min" | "minute" | "minutes" => ("time", 60.0, 0.0),
            "h" | "hr" | "hour" | "hours" => ("time", 3600.0, 0.0),
            "c" | "°c" | "celsius" => ("temperature", 1.0, 273.15),
            "f" | "°f" | "fahrenheit" => ("temperature", 5.0 / 9.0, 255.3722222222222),
            "k" | "kelvin" => ("temperature", 1.0, 0.0),
            _ => return None,
        })
    };
    let (fd, fs, fo) = unit(from)?;
    let (td, ts, to) = unit(to)?;
    if fd != td {
        return None;
    }
    Some((value * fs + fo - to) / ts)
}
struct ArithmeticParser<'a> {
    input: &'a [u8],
    position: usize,
}
impl<'a> ArithmeticParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input: input.as_bytes(),
            position: 0,
        }
    }
    fn parse(mut self) -> Option<f64> {
        let v = self.expression()?;
        self.space();
        (self.position == self.input.len()).then_some(v)
    }
    fn space(&mut self) {
        while self.position < self.input.len() && self.input[self.position].is_ascii_whitespace() {
            self.position += 1;
        }
    }
    fn expression(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        loop {
            self.space();
            match self.input.get(self.position).copied() {
                Some(b'+') => {
                    self.position += 1;
                    v += self.term()?
                }
                Some(b'-') => {
                    self.position += 1;
                    v -= self.term()?
                }
                _ => return Some(v),
            }
        }
    }
    fn term(&mut self) -> Option<f64> {
        let mut v = self.factor()?;
        loop {
            self.space();
            match self.input.get(self.position).copied() {
                Some(b'*') => {
                    self.position += 1;
                    v *= self.factor()?
                }
                Some(b'/') => {
                    self.position += 1;
                    let d = self.factor()?;
                    if d == 0.0 {
                        return None;
                    }
                    v /= d;
                }
                _ => return Some(v),
            }
        }
    }
    fn factor(&mut self) -> Option<f64> {
        self.space();
        match self.input.get(self.position).copied()? {
            b'+' => {
                self.position += 1;
                self.factor()
            }
            b'-' => {
                self.position += 1;
                Some(-self.factor()?)
            }
            b'(' => {
                self.position += 1;
                let v = self.expression()?;
                self.space();
                if self.input.get(self.position) != Some(&b')') {
                    return None;
                }
                self.position += 1;
                Some(v)
            }
            _ => {
                let start = self.position;
                let mut dots = 0;
                while self.position < self.input.len()
                    && (self.input[self.position].is_ascii_digit()
                        || self.input[self.position] == b'.')
                {
                    if self.input[self.position] == b'.' {
                        dots += 1;
                    }
                    self.position += 1;
                }
                if self.position == start || dots > 1 {
                    return None;
                }
                std::str::from_utf8(&self.input[start..self.position])
                    .ok()?
                    .parse()
                    .ok()
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn check(kind: &str) -> DomainCheck {
        DomainCheck {
            id: "check-1".into(),
            kind: kind.into(),
            ..DomainCheck::default()
        }
    }
    #[test]
    fn coverage_catalog_matches_dispatch_and_never_claims_general_semantics() {
        let catalog = coverage_catalog();
        let kinds = catalog["supported_kinds"].as_array().unwrap();
        assert_eq!(
            kinds
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>(),
            supported_check_kinds()
        );
        assert_eq!(catalog["unsupported_policy"], "reject_dataset_check");
        assert!(catalog["limitations"].as_array().unwrap().len() >= 5);
        assert!(!supported_check_kinds().contains(&"semantic_correctness"));
        assert!(!supported_check_kinds().contains(&"premise_verification"));
    }

    #[test]
    fn arithmetic_precedence_and_parentheses() {
        let mut c = check("arithmetic");
        c.expression = Some("2*(3+4)-1".into());
        assert_eq!(
            evaluate(&[c], "The result is 13.").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn arithmetic_rejects_wrong_value() {
        let mut c = check("arithmetic");
        c.expression = Some("2*8".into());
        assert_eq!(
            evaluate(&[c], "The result is 15.").unwrap()[0].status,
            "failed"
        );
    }
    #[test]
    fn unit_conversion_is_independently_calculated() {
        let mut c = check("unit_conversion");
        c.input_value = Some(1.0);
        c.input_unit = Some("km".into());
        c.output_unit = Some("m".into());
        assert_eq!(
            evaluate(&[c], "1 km equals 1000 m.").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn config_pairs_are_checked() {
        let mut c = check("configuration");
        c.config_requirements = vec![ConfigRequirement {
            key: "MaxConnections".into(),
            value: "200".into(),
        }];
        assert_eq!(
            evaluate(&[c], "MaxConnections = 200").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn unit_conversion_accepts_explicit_rounding_tolerance() {
        let mut c = check("unit_conversion");
        c.input_value = Some(1.0);
        c.input_unit = Some("ft".into());
        c.output_unit = Some("m".into());
        assert_eq!(
            evaluate(&[c], "1 foot is approximately 0.305 m.").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn invalid_tolerance_is_rejected() {
        let mut c = check("arithmetic");
        c.expression = Some("2+2".into());
        c.tolerance = Some(f64::NAN);
        assert!(evaluate(&[c], "4").is_err());
    }
    #[test]
    fn arithmetic_assertion_scope_prevents_unrelated_number_match() {
        let mut c = check("arithmetic");
        c.expression = Some("6*7".into());
        c.assertion = Some("the calculated result is".into());
        assert_eq!(
            evaluate(&[c], "The version is 42. The calculated result is 41.").unwrap()[0].status,
            "failed"
        );
    }
    #[test]
    fn config_parser_accepts_yaml_toml_and_ini_spacing() {
        let mut c = check("configuration");
        c.config_requirements = vec![ConfigRequirement {
            key: "MaxConnections".into(),
            value: "200".into(),
        }];
        assert_eq!(
            evaluate(&[c], "MaxConnections : 200").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn arithmetic_accepts_percent_equivalent_values() {
        let mut c = check("arithmetic");
        c.expression = Some("2/100".into());
        assert_eq!(
            evaluate(&[c], "The result is 2%.").unwrap()[0].status,
            "passed"
        );
    }
    #[test]
    fn citation_markers_cannot_satisfy_numeric_domain_checks() {
        let mut c = check("arithmetic");
        c.expression = Some("1".into());
        assert_eq!(
            evaluate(&[c], "The result is 2 [K1].").unwrap()[0].status,
            "failed"
        );
    }
    #[test]
    fn sandboxed_execution_uses_oci_adapter_and_windows_fails_closed() {
        let mut c = check("code_execution");
        c.language = Some("rust".into());
        c.expected_output = Some("42".into());
        let tick = char::from(96);
        let answer = format!(
            "{tick}{tick}{tick}rust\nfn main() {{ println!(\"42\"); }}\n{tick}{tick}{tick}"
        );
        let status = evaluate(&[c], &answer).unwrap().remove(0);
        assert!(
            status.status == "passed" || status.status == "unavailable",
            "unexpected sandbox result: {}",
            status.detail
        );
        if cfg!(target_os = "windows") {
            assert_eq!(status.status, "unavailable");
            assert!(status.detail.contains("Windows-native isolated code execution is not configured"));
        } else if status.status == "passed" {
            assert!(status.detail.contains("stdout_matches_expected=true"));
        }
    }

    #[test]
    fn incompatible_units_are_rejected() {
        let mut c = check("unit_conversion");
        c.input_value = Some(1.0);
        c.input_unit = Some("kg".into());
        c.output_unit = Some("m".into());
        assert!(evaluate(&[c], "1").is_err());
    }
    #[test]
    fn code_execution_requires_expected_output_and_known_runtime() {
        let mut c = check("code_execution");
        c.language = Some("unknown-language".into());
        assert!(evaluate(&[c.clone()], "answer").is_err());
        c.expected_output = Some(String::new());
        let tick = char::from(96);
        let answer = format!("{tick}{tick}{tick}unknown-language\nsource\n{tick}{tick}{tick}");
        assert_eq!(evaluate(&[c], &answer).unwrap()[0].status, "unavailable");
    }
}
