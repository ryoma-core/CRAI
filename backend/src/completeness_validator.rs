use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
struct NumberedItem {
    number: u32,
    label: String,
    explicit_number: bool,
}

fn normalize_label(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn parse_numbered_line(line: &str) -> Option<NumberedItem> {
    let mut text = line.trim();

    while let Some(rest) = text.strip_prefix('#') {
        text = rest.trim_start();
    }

    let digit_count = text.chars().take_while(|c| c.is_ascii_digit()).count();

    if digit_count == 0 {
        return None;
    }

    let number = text[..digit_count].parse::<u32>().ok()?;
    let remainder = &text[digit_count..];

    let separator = remainder.chars().next()?;

    if !matches!(separator, '.' | ')' | ':' | '、') {
        return None;
    }

    let label = normalize_label(remainder[separator.len_utf8()..].trim());

    if label.is_empty() {
        return None;
    }

    Some(NumberedItem {
        number,
        label,
        explicit_number: true,
    })
}

fn parse_bulleted_line(line: &str, ordinal: u32) -> Option<NumberedItem> {
    let text = line.trim_start();
    let mut item = text
        .strip_prefix("- ")
        .or_else(|| text.strip_prefix("* "))
        .or_else(|| text.strip_prefix("+ "))
        .or_else(|| text.strip_prefix("• "))?;
    item = item.trim_start();
    if let Some(rest) = item
        .strip_prefix("[ ] ")
        .or_else(|| item.strip_prefix("[x] "))
        .or_else(|| item.strip_prefix("[X] "))
    {
        item = rest.trim_start();
    }
    let label = normalize_label(item.trim());
    if label.is_empty() {
        return None;
    }
    Some(NumberedItem {
        number: ordinal,
        label,
        explicit_number: false,
    })
}

fn extract_numbered_items(text: &str) -> Vec<NumberedItem> {
    let mut items = Vec::new();

    for line in text.lines() {
        if let Some(item) = parse_numbered_line(line) {
            items.push(item);
            continue;
        }
        let next_ordinal = items
            .iter()
            .map(|item| item.number)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        if let Some(item) = parse_bulleted_line(line, next_ordinal) {
            items.push(item);
        }
    }

    items
}

fn label_has_word_prefix(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(char::is_whitespace))
}

fn item_matches(requested: &NumberedItem, candidate: &NumberedItem) -> bool {
    if requested.explicit_number
        && candidate.explicit_number
        && candidate.number != requested.number
    {
        return false;
    }

    candidate.label == requested.label
        || label_has_word_prefix(&candidate.label, &requested.label)
        || label_has_word_prefix(&requested.label, &candidate.label)
}

pub fn validate_response(response: &mut Value, question: &str) {
    let requested = extract_numbered_items(question);

    let answer = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("");

    let answered = extract_numbered_items(answer);

    // Own the value before mutating the response below. A borrowed &str
    // into response would conflict with the mutable JSON writes.
    let finish_reason = response
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();

    // Match each requested section to at most one answer heading. This prevents
    // one heading from satisfying repeated acceptance criteria.
    let mut consumed = vec![false; answered.len()];
    let mut matched = Vec::new();
    let mut missing = Vec::new();
    for item in &requested {
        let candidate = answered
            .iter()
            .enumerate()
            .find(|(index, candidate)| !consumed[*index] && item_matches(item, candidate));
        if let Some((index, _)) = candidate {
            consumed[index] = true;
            matched.push(if item.explicit_number {
                format!("{}. {}", item.number, item.label)
            } else {
                format!("- {}", item.label)
            });
        } else {
            missing.push(if item.explicit_number {
                format!("{}. {}", item.number, item.label)
            } else {
                format!("- {}", item.label)
            });
        }
    }

    let status = if finish_reason == "length" {
        "truncated"
    } else if requested.is_empty() {
        "not_assessed"
    } else if !missing.is_empty() {
        "incomplete"
    } else {
        "complete"
    };

    response["crai_completeness"] = json!({
        "status": status,
        "requested_sections": requested.len(),
        "matched_sections": matched,
        "missing_sections": missing,
        "finish_reason": finish_reason,
        "validation_scope": "numbered_and_bulleted_section_items"
    });

    let completion_tokens = response
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64);
    let completion_status = match finish_reason.as_str() {
        "stop" => "complete",
        "length" => "truncated",
        _ => "unknown",
    };
    response["crai_completion"] = json!({
        "status": completion_status,
        "finish_reason": finish_reason,
        "completion_tokens": completion_tokens,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_numbered_sections() {
        let items = extract_numbered_items("1. Ownership\n2. Borrowing\n3. Lifetime");

        assert_eq!(items.len(), 3);
        assert_eq!(items[0].number, 1);
        assert_eq!(items[0].label, "ownership");
    }

    #[test]
    fn extracts_markdown_headings() {
        let items = extract_numbered_items("### 1. Ownership\n## 2. Borrowing");

        assert_eq!(items.len(), 2);
    }

    #[test]
    fn extracts_bulleted_and_checklist_sections() {
        let items = extract_numbered_items("- Ownership\n- [ ] Borrowing\n- [x] Lifetime");
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|item| !item.explicit_number));
        assert_eq!(items[1].label, "borrowing");
    }

    #[test]
    fn bullet_requirements_match_numbered_answer_sections_by_label() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Ownership\n2. Borrowing" }
            }]
        });
        validate_response(&mut response, "- Ownership\n- Borrowing");
        assert_eq!(response["crai_completeness"]["status"], "complete");
        assert_eq!(response["crai_completeness"]["requested_sections"], 2);
    }

    #[test]
    fn missing_bullet_requirement_is_reported() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "- Ownership" }
            }]
        });
        validate_response(&mut response, "- Ownership\n- Borrowing");
        assert_eq!(response["crai_completeness"]["status"], "incomplete");
        assert_eq!(
            response["crai_completeness"]["missing_sections"][0],
            "- borrowing"
        );
    }

    #[test]
    fn detects_missing_sections() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": "1. Ownership\n2. Borrowing"
                }
            }]
        });

        validate_response(&mut response, "1. Ownership\n2. Borrowing\n3. Lifetime");

        assert_eq!(response["crai_completeness"]["status"], "incomplete");

        assert_eq!(
            response["crai_completeness"]["missing_sections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn detects_complete_response() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": "1. Ownership\n2. Borrowing\n3. Lifetime"
                }
            }]
        });

        validate_response(&mut response, "1. Ownership\n2. Borrowing\n3. Lifetime");

        assert_eq!(response["crai_completeness"]["status"], "complete");
    }

    #[test]
    fn does_not_accept_substring_heading_collisions() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Authentication" }
            }]
        });
        validate_response(&mut response, "1. Auth");
        assert_eq!(response["crai_completeness"]["status"], "incomplete");
    }

    #[test]
    fn accepts_heading_with_additional_words_at_word_boundary() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Ownership model and borrowing rules" }
            }]
        });
        validate_response(&mut response, "1. Ownership");
        assert_eq!(response["crai_completeness"]["status"], "complete");
    }

    #[test]
    fn checks_distinct_sections_even_when_their_numbers_repeat() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Ownership" }
            }]
        });
        validate_response(&mut response, "1. Ownership\n1. Borrowing");
        assert_eq!(response["crai_completeness"]["status"], "incomplete");
        assert_eq!(response["crai_completeness"]["requested_sections"], 2);
        assert_eq!(
            response["crai_completeness"]["missing_sections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn one_answer_heading_cannot_satisfy_repeated_acceptance_criteria() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Ownership" }
            }]
        });
        validate_response(&mut response, "1. Ownership\n1. Ownership");
        assert_eq!(response["crai_completeness"]["status"], "incomplete");
        assert_eq!(
            response["crai_completeness"]["matched_sections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            response["crai_completeness"]["missing_sections"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn repeated_acceptance_criteria_require_distinct_answer_headings() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "1. Ownership\n1. Ownership" }
            }]
        });
        validate_response(&mut response, "1. Ownership\n1. Ownership");
        assert_eq!(response["crai_completeness"]["status"], "complete");
        assert_eq!(
            response["crai_completeness"]["matched_sections"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn detects_length_finish_reason() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "length",
                "message": {
                    "content": "1. Ownership"
                }
            }]
        });

        validate_response(&mut response, "1. Ownership\n2. Borrowing");

        assert_eq!(response["crai_completeness"]["status"], "truncated");
    }

    #[test]
    fn reports_truncation_for_unstructured_answers() {
        let mut response = json!({
            "usage": { "completion_tokens": 1024 },
            "choices": [{
                "finish_reason": "length",
                "message": { "content": "The answer stopped mid-sentence" }
            }]
        });

        validate_response(&mut response, "Explain the architecture.");

        assert_eq!(response["crai_completion"]["status"], "truncated");
        assert_eq!(response["crai_completion"]["finish_reason"], "length");
        assert_eq!(response["crai_completion"]["completion_tokens"], 1024);
    }

    #[test]
    fn owns_finish_reason_before_mutating_response_metadata() {
        let mut response = json!({
            "usage": { "completion_tokens": 64 },
            "choices": [{
                "finish_reason": "stop",
                "message": { "content": "A complete answer." }
            }]
        });

        validate_response(&mut response, "Explain the architecture.");

        assert_eq!(response["crai_completeness"]["finish_reason"], "stop");
        assert_eq!(response["crai_completion"]["status"], "complete");
    }

    #[test]
    fn skips_unstructured_questions() {
        let mut response = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": "Rust uses ownership."
                }
            }]
        });

        validate_response(&mut response, "Explain Rust ownership.");

        assert_eq!(response["crai_completeness"]["status"], "not_assessed");
    }
}
