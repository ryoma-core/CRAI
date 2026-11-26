use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct DomainCheck {
    pub id: String,
    pub kind: String,
    #[serde(default)] pub expression: Option<String>,
    #[serde(default)] pub input_value: Option<f64>,
    #[serde(default)] pub input_unit: Option<String>,
    #[serde(default)] pub output_unit: Option<String>,
    #[serde(default)] pub config_requirements: Vec<ConfigRequirement>,
    #[serde(default)] pub language: Option<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ConfigRequirement { pub key: String, pub value: String }
#[derive(Debug, Clone, Serialize)]
pub struct DomainCheckResult {
    pub check_id: String, pub kind: String, pub status: String,
    pub expected_value: Option<f64>, pub observed_value: Option<f64>, pub detail: String,
}
pub fn evaluate(checks: &[DomainCheck], answer: &str) -> Result<Vec<DomainCheckResult>, String> {
    if checks.len() > 64 { return Err("A case may contain at most 64 deterministic domain checks".into()); }
    let mut seen = std::collections::HashSet::new();
    let mut output = Vec::with_capacity(checks.len());
    for check in checks {
        if check.id.trim().is_empty() || check.id.len() > 128 || !seen.insert(check.id.trim()) {
            return Err("Domain check IDs must be non-empty, unique and at most 128 bytes".into());
        }
        output.push(match check.kind.as_str() {
            "arithmetic" => verify_arithmetic(check, answer)?,
            "unit_conversion" => verify_unit_conversion(check, answer)?,
            "configuration" => verify_configuration(check, answer)?,
            "code_compilation" => verify_code_compilation(check, answer)?,
            other => return Err(format!("Unsupported deterministic domain check kind: {other}")),
        });
    }
    Ok(output)
}
fn result(c: &DomainCheck, status: &str, expected: Option<f64>, observed: Option<f64>, detail: impl Into<String>) -> DomainCheckResult {
    DomainCheckResult { check_id:c.id.clone(), kind:c.kind.clone(), status:status.into(), expected_value:expected, observed_value:observed, detail:detail.into() }
}
fn verify_arithmetic(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let expression = c.expression.as_deref().ok_or_else(|| format!("Arithmetic check {} requires expression", c.id))?;
    let expected = ArithmeticParser::new(expression).parse().filter(|v| v.is_finite())
        .ok_or_else(|| format!("Arithmetic check {} has an invalid expression or non-finite result", c.id))?;
    let observed = find_numeric_answer(answer, expected);
    Ok(result(c, if observed.is_some() {"passed"} else {"failed"}, Some(expected), observed,
        if observed.is_some() {"The answer contains the independently computed arithmetic result."}
        else {"The answer does not contain the independently computed arithmetic result."}))
}
fn verify_unit_conversion(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let value = c.input_value.ok_or_else(|| format!("Unit conversion {} requires input_value", c.id))?;
    let from = c.input_unit.as_deref().ok_or_else(|| format!("Unit conversion {} requires input_unit", c.id))?;
    let to = c.output_unit.as_deref().ok_or_else(|| format!("Unit conversion {} requires output_unit", c.id))?;
    let expected = convert_unit(value, from, to).ok_or_else(|| format!("Unit conversion {} uses unsupported or incompatible units", c.id))?;
    let unit_present = answer.to_lowercase().split(|ch: char| !(ch.is_alphanumeric() || ch == '°')).any(|token| token == to.to_lowercase());
    let observed = find_numeric_answer(answer, expected);
    let passed = unit_present && observed.is_some();
    Ok(result(c, if passed {"passed"} else {"failed"}, Some(expected), observed,
        if passed {"The converted value and target unit are both present."} else {"The answer must contain both the independently converted value and target unit."}))
}
fn verify_configuration(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    if c.config_requirements.is_empty() { return Err(format!("Configuration check {} requires config_requirements", c.id)); }
    let normalized = answer.to_lowercase();
    let missing = c.config_requirements.iter().filter(|pair| {
        if pair.key.trim().is_empty() { return true; }
        let key = pair.key.to_lowercase(); let value = pair.value.to_lowercase();
        !normalized.contains(&format!("{key}={value}")) && !normalized.contains(&format!("{key}: {value}"))
    }).map(|pair| pair.key.clone()).collect::<Vec<_>>();
    let passed = missing.is_empty();
    Ok(result(c, if passed {"passed"} else {"failed"}, None, None,
        if passed {"All required configuration key/value pairs are present."} else { return Ok(result(c, "failed", None, None, format!("Missing or incorrect configuration keys: {}", missing.join(", ")))) }))
}
fn verify_code_compilation(c: &DomainCheck, answer: &str) -> Result<DomainCheckResult, String> {
    let language = c.language.as_deref().ok_or_else(|| format!("Code compilation check {} requires language", c.id))?;
    let tick = char::from(96);
    let fence = format!("{tick}{tick}{tick}{language}");
    let Some(start) = answer.to_lowercase().find(&fence.to_lowercase()) else {
        return Ok(result(c, "failed", None, None, format!("No fenced {language} code block was found.")));
    };
    let code_start = answer[start..].find('\n').map(|offset| start + offset + 1)
        .ok_or_else(|| format!("Code block {} has no body", c.id))?;
    let close = format!("{tick}{tick}{tick}");
    let code_end = answer[code_start..].find(&close).map(|offset| code_start + offset)
        .ok_or_else(|| format!("Code block {} is not closed", c.id))?;
    if answer[code_start..code_end].len() > 64 * 1024 {
        return Ok(result(c, "failed", None, None, "Code block exceeds the 64 KiB compilation limit."));
    }
    // Never execute generated code in the API process. Compilation requires a separately
    // sandboxed compiler adapter; absence is reported as unavailable, never as success.
    Ok(result(c, "unavailable", None, None, format!("No isolated syntax-compiler adapter is configured for {language}.")))
}
fn find_numeric_answer(answer: &str, expected: f64) -> Option<f64> {
    let mut token = String::new(); let mut values = Vec::new();
    for ch in answer.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || matches!(ch, '.' | ',' | '-' | '+') { token.push(ch); }
        else if !token.is_empty() {
            if let Some(v) = token.replace(',', "").parse::<f64>().ok().filter(|v| v.is_finite()) { values.push(v); }
            token.clear();
        }
    }
    values.into_iter().find(|v| (v - expected).abs() <= 1e-9_f64.max(expected.abs() * 1e-9))
}
fn convert_unit(value: f64, from: &str, to: &str) -> Option<f64> {
    let unit = |name: &str| -> Option<(&'static str, f64, f64)> { Some(match name.trim().to_ascii_lowercase().as_str() {
        "m"|"meter"|"meters" => ("length",1.0,0.0), "km"|"kilometer"|"kilometers" => ("length",1000.0,0.0),
        "cm"|"centimeter"|"centimeters" => ("length",0.01,0.0), "mm"|"millimeter"|"millimeters" => ("length",0.001,0.0),
        "in"|"inch"|"inches" => ("length",0.0254,0.0), "ft"|"foot"|"feet" => ("length",0.3048,0.0),
        "g"|"gram"|"grams" => ("mass",0.001,0.0), "kg"|"kilogram"|"kilograms" => ("mass",1.0,0.0),
        "lb"|"lbs"|"pound"|"pounds" => ("mass",0.45359237,0.0),
        "ms"|"millisecond"|"milliseconds" => ("time",0.001,0.0), "s"|"sec"|"second"|"seconds" => ("time",1.0,0.0),
        "min"|"minute"|"minutes" => ("time",60.0,0.0), "h"|"hr"|"hour"|"hours" => ("time",3600.0,0.0),
        "c"|"°c"|"celsius" => ("temperature",1.0,273.15), "f"|"°f"|"fahrenheit" => ("temperature",5.0/9.0,255.3722222222222),
        "k"|"kelvin" => ("temperature",1.0,0.0), _ => return None,
    }) };
    let (fd,fs,fo)=unit(from)?; let (td,ts,to)=unit(to)?;
    if fd != td { return None; } Some((value*fs+fo-to)/ts)
}
struct ArithmeticParser<'a> { input:&'a [u8], position:usize }
impl<'a> ArithmeticParser<'a> {
    fn new(input:&'a str)->Self { Self{input:input.as_bytes(),position:0} }
    fn parse(mut self)->Option<f64> { let v=self.expression()?; self.space(); (self.position==self.input.len()).then_some(v) }
    fn space(&mut self) { while self.position<self.input.len() && self.input[self.position].is_ascii_whitespace(){self.position+=1;} }
    fn expression(&mut self)->Option<f64>{let mut v=self.term()?;loop{self.space();match self.input.get(self.position).copied(){Some(b'+')=>{self.position+=1;v+=self.term()?},Some(b'-')=>{self.position+=1;v-=self.term()?},_=>return Some(v)}}}
    fn term(&mut self)->Option<f64>{let mut v=self.factor()?;loop{self.space();match self.input.get(self.position).copied(){Some(b'*')=>{self.position+=1;v*=self.factor()?},Some(b'/')=>{self.position+=1;let d=self.factor()?;if d==0.0{return None;}v/=d;},_=>return Some(v)}}}
    fn factor(&mut self)->Option<f64>{self.space();match self.input.get(self.position).copied()?{
        b'+'=>{self.position+=1;self.factor()},b'-'=>{self.position+=1;Some(-self.factor()?)},
        b'('=>{self.position+=1;let v=self.expression()?;self.space();if self.input.get(self.position)!=Some(&b')'){return None;}self.position+=1;Some(v)},
        _=>{let start=self.position;let mut dots=0;while self.position<self.input.len()&&(self.input[self.position].is_ascii_digit()||self.input[self.position]==b'.'){if self.input[self.position]==b'.'{dots+=1;}self.position+=1;}if self.position==start||dots>1{return None;}std::str::from_utf8(&self.input[start..self.position]).ok()?.parse().ok()}
    }}
}
#[cfg(test)]
mod tests {
    use super::*;
    fn check(kind:&str)->DomainCheck{DomainCheck{id:"check-1".into(),kind:kind.into(),..DomainCheck::default()}}
    #[test] fn arithmetic_precedence_and_parentheses(){let mut c=check("arithmetic");c.expression=Some("2*(3+4)-1".into());assert_eq!(evaluate(&[c],"The result is 13.").unwrap()[0].status,"passed");}
    #[test] fn arithmetic_rejects_wrong_value(){let mut c=check("arithmetic");c.expression=Some("2*8".into());assert_eq!(evaluate(&[c],"The result is 15.").unwrap()[0].status,"failed");}
    #[test] fn unit_conversion_is_independently_calculated(){let mut c=check("unit_conversion");c.input_value=Some(1.0);c.input_unit=Some("km".into());c.output_unit=Some("m".into());assert_eq!(evaluate(&[c],"1 km equals 1000 m.").unwrap()[0].status,"passed");}
    #[test] fn config_pairs_are_checked(){let mut c=check("configuration");c.config_requirements=vec![ConfigRequirement{key:"MaxConnections".into(),value:"200".into()}];assert_eq!(evaluate(&[c],"MaxConnections = 200").unwrap()[0].status,"passed");}
    #[test] fn incompatible_units_are_rejected(){let mut c=check("unit_conversion");c.input_value=Some(1.0);c.input_unit=Some("kg".into());c.output_unit=Some("m".into());assert!(evaluate(&[c],"1").is_err());}
}
