use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Section<'a> {
    index: usize,
    heading: Option<&'a str>,
    anchor: Option<&'a str>,
    text: &'a str,
}

fn section_key(section: &Section<'_>, occurrence: usize) -> String {
    let identity = section
        .heading
        .filter(|value| !value.trim().is_empty())
        .map(|value| format!("heading:{}", normalize_identity(value)))
        .or_else(|| {
            section
                .anchor
                .filter(|value| !value.trim().is_empty())
                .map(|value| format!("anchor:{}", normalize_identity(value)))
        })
        .unwrap_or_else(|| format!("index:{}", section.index));
    format!("{identity}#{occurrence}")
}

fn normalize_identity(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn sections(artifact: &Value) -> Vec<Section<'_>> {
    artifact
        .get("sections")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .map(|(index, item)| Section {
                    index,
                    heading: item.get("heading").and_then(Value::as_str),
                    anchor: item.get("anchor").and_then(Value::as_str),
                    text: item.get("text").and_then(Value::as_str).unwrap_or(""),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn compare_artifacts(previous: &Value, latest: &Value) -> Value {
    let previous_sections = sections(previous);
    let latest_sections = sections(latest);

    let mut previous_occurrences: HashMap<String, usize> = HashMap::new();
    let mut latest_occurrences: HashMap<String, usize> = HashMap::new();
    let mut previous_by_key = HashMap::new();
    let mut latest_by_key = HashMap::new();

    for section in &previous_sections {
        let base = section
            .heading
            .filter(|value| !value.trim().is_empty())
            .map(|value| format!("heading:{}", normalize_identity(value)))
            .or_else(|| {
                section
                    .anchor
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| format!("anchor:{}", normalize_identity(value)))
            })
            .unwrap_or_else(|| format!("index:{}", section.index));
        let occurrence = previous_occurrences.entry(base).or_insert(0);
        previous_by_key.insert(section_key(section, *occurrence), section);
        *occurrence += 1;
    }
    for section in &latest_sections {
        let base = section
            .heading
            .filter(|value| !value.trim().is_empty())
            .map(|value| format!("heading:{}", normalize_identity(value)))
            .or_else(|| {
                section
                    .anchor
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| format!("anchor:{}", normalize_identity(value)))
            })
            .unwrap_or_else(|| format!("index:{}", section.index));
        let occurrence = latest_occurrences.entry(base).or_insert(0);
        latest_by_key.insert(section_key(section, *occurrence), section);
        *occurrence += 1;
    }

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut unchanged = 0usize;
    let mut matched_latest = HashSet::new();

    for (key, old) in &previous_by_key {
        match latest_by_key.get(key) {
            None => removed.push(json!({
                "previous_section_index": old.index,
                "heading": old.heading,
                "anchor": old.anchor
            })),
            Some(new) => {
                matched_latest.insert(key.clone());
                if old.text == new.text {
                    unchanged += 1;
                } else {
                    modified.push(json!({
                        "previous_section_index": old.index,
                        "latest_section_index": new.index,
                        "previous_heading": old.heading,
                        "latest_heading": new.heading,
                        "previous_characters": old.text.chars().count(),
                        "latest_characters": new.text.chars().count()
                    }));
                }
            }
        }
    }
    for (key, new) in &latest_by_key {
        if !matched_latest.contains(key) {
            added.push(json!({
                "latest_section_index": new.index,
                "heading": new.heading,
                "anchor": new.anchor
            }));
        }
    }

    added.sort_by_key(|item| item["latest_section_index"].as_u64().unwrap_or(u64::MAX));
    removed.sort_by_key(|item| item["previous_section_index"].as_u64().unwrap_or(u64::MAX));
    modified.sort_by_key(|item| item["latest_section_index"].as_u64().unwrap_or(u64::MAX));

    json!({
        "comparison": "heading_aware_exact_text_v1",
        "summary": {
            "added": added.len(),
            "removed": removed.len(),
            "modified": modified.len(),
            "unchanged": unchanged
        },
        "added": added,
        "removed": removed,
        "modified": modified,
        "note": "Sections are matched by normalized heading, then anchor, with positional fallback when neither is available. Text changes are exact comparisons, not semantic truth judgments."
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn heading_diff_survives_section_reordering() {
        let previous = json!({"sections":[
            {"heading":"Overview","anchor":"overview","text":"Intro"},
            {"heading":"Details","anchor":"details","text":"Body"}
        ]});
        let latest = json!({"sections":[
            {"heading":"Details","anchor":"details","text":"Body"},
            {"heading":"Overview","anchor":"overview","text":"Intro"}
        ]});
        let diff = compare_artifacts(&previous, &latest);
        assert_eq!(diff["summary"]["unchanged"], 2);
        assert_eq!(diff["summary"]["added"], 0);
        assert_eq!(diff["summary"]["removed"], 0);
    }

    #[test]
    fn heading_diff_detects_content_change_and_new_section() {
        let previous = json!({"sections":[
            {"heading":"Overview","text":"Old text"},
            {"heading":"Removed","text":"Gone"}
        ]});
        let latest = json!({"sections":[
            {"heading":"Overview","text":"New text"},
            {"heading":"Added","text":"Here"}
        ]});
        let diff = compare_artifacts(&previous, &latest);
        assert_eq!(diff["summary"]["modified"], 1);
        assert_eq!(diff["summary"]["added"], 1);
        assert_eq!(diff["summary"]["removed"], 1);
    }

    #[test]
    fn heading_diff_uses_position_only_without_heading_or_anchor() {
        let previous = json!({"sections":[{"text":"Same"}]});
        let latest = json!({"sections":[{"text":"Same"}]});
        let diff = compare_artifacts(&previous, &latest);
        assert_eq!(diff["summary"]["unchanged"], 1);
    }
}
