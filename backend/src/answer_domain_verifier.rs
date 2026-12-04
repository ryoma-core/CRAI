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
            "Code checks remain unavailable until a Windows-native isolated sandbox is configured; generated code is never executed on the backend host.",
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
    _language: &str,
    _code: &str,
    _execute: bool,
) -> Result<(i32, String, String), SandboxFailure> {
    // Never execute generated code on the backend host. The previous adapters
    // depended on Linux Bubblewrap or Docker Linux containers, neither of which
    // is part of CRAI's Windows-only runtime. Until a Windows Sandbox/AppContainer
    // adapter is implemented and verified, report the check as unavailable.
    Err(SandboxFailure::Unavailable(
        "Windows-native isolated code execution is not configured; refusing to execute generated code on the backend host".into(),
    ))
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
    fn code_execution_fails_closed_without_windows_sandbox() {
        let mut c = check("code_execution");
        c.language = Some("rust".into());
        c.expected_output = Some("42".into());
        let tick = char::from(96);
        let answer = format!(
            "{tick}{tick}{tick}rust\nfn main() {{ println!(\"42\"); }}\n{tick}{tick}{tick}"
        );
        let status = evaluate(&[c], &answer).unwrap().remove(0);
        assert!(
            status.status == "unavailable",
            "code must never run without a Windows-native sandbox: {}",
            status.detail
        );
        assert!(status.detail.contains("Windows-native isolated code execution is not configured"));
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
