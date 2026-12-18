use serde::Serialize;
use sha2::{Digest, Sha256};

const MAX_EXTRACTED_CHARS: usize = 2_000_000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExtractedSection {
    pub heading: Option<String>,
    pub anchor: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ExtractedDocument {
    pub format: String,
    pub source_sha256: String,
    pub character_count: usize,
    pub sections: Vec<ExtractedSection>,
}

fn bomless_utf16_hint(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    let mut even_zero = 0usize;
    let mut odd_zero = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == 0 {
            if index % 2 == 0 {
                even_zero += 1;
            } else {
                odd_zero += 1;
            }
        }
    }
    let even_count = bytes.len().div_ceil(2);
    let odd_count = bytes.len() / 2;
    let even_ratio = even_zero as f64 / even_count.max(1) as f64;
    let odd_ratio = odd_zero as f64 / odd_count.max(1) as f64;
    if odd_ratio > 0.25 && even_ratio < 0.10 {
        Some("possible UTF-16LE without BOM")
    } else if even_ratio > 0.25 && odd_ratio < 0.10 {
        Some("possible UTF-16BE without BOM")
    } else {
        None
    }
}

pub fn decode_text_source(bytes: &[u8]) -> Result<String, String> {
    if let Some(payload) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(payload)
            .map(|value| value.to_owned())
            .map_err(|error| {
                format!(
                    "invalid UTF-8 after BOM at byte offset {} (error_len={:?})",
                    error.valid_up_to() + 3,
                    error.error_len()
                )
            });
    }
    let utf16 = bytes
        .strip_prefix(&[0xFF, 0xFE])
        .map(|payload| (payload, true, "UTF-16LE"))
        .or_else(|| {
            bytes
                .strip_prefix(&[0xFE, 0xFF])
                .map(|payload| (payload, false, "UTF-16BE"))
        });
    if let Some((payload, little_endian, label)) = utf16 {
        if payload.len() % 2 != 0 {
            return Err(format!(
                "{label} has an incomplete code unit at byte offset {}",
                bytes.len() - 1
            ));
        }
        let units: Vec<u16> = payload
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if little_endian {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect();
        return String::from_utf16(&units).map_err(|_| {
            let mut index = 0usize;
            let invalid = loop {
                if index >= units.len() {
                    break payload.len();
                }
                let unit = units[index];
                if (0xD800..=0xDBFF).contains(&unit) {
                    if index + 1 >= units.len() || !(0xDC00..=0xDFFF).contains(&units[index + 1]) {
                        break index * 2;
                    }
                    index += 2;
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    break index * 2;
                } else {
                    index += 1;
                }
            };
            format!("invalid {label} surrogate at byte offset {}", invalid + 2)
        });
    }
    if let Some(hint) = bomless_utf16_hint(bytes) {
        return Err(format!(
            "{hint}; no BOM is present, so the encoding was not guessed or auto-decoded"
        ));
    }
    std::str::from_utf8(bytes).map(|value|value.to_owned()).map_err(|error|
        format!("invalid UTF-8 at byte offset {} (error_len={:?}); legacy code page was not guessed",
            error.valid_up_to(), error.error_len())
    )
}

pub fn extract_document(bytes: &[u8], content_type: &str) -> Result<ExtractedDocument, String> {
    if bytes.is_empty() {
        return Err("Source document is empty".to_string());
    }
    if bytes.len() > 8 * 1024 * 1024 {
        return Err("Source document exceeds the 8 MiB extraction input limit".to_string());
    }
    let source_sha256 = hex::encode(Sha256::digest(bytes));
    if bytes.starts_with(b"%PDF-") {
        return Err("PDF extraction is not enabled in this build; the original is preserved but text extraction is unsupported".to_string());
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Err("ZIP-based Office extraction is not enabled in this build; the original is preserved but text extraction is unsupported".to_string());
    }
    let decoded_text = decode_text_source(bytes)?;
    let text = decoded_text.as_str();
    let declared_media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let media_type = if declared_media_type.is_empty()
        || declared_media_type == "application/octet-stream"
        || declared_media_type == "binary/octet-stream"
    {
        let trimmed = text.trim_start();
        if trimmed.starts_with("<!doctype html") || trimmed.starts_with("<html") {
            "text/html".to_string()
        } else if trimmed.starts_with('<') {
            "application/xml".to_string()
        } else if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
            "application/json".to_string()
        } else {
            "text/plain".to_string()
        }
    } else {
        declared_media_type
    };

    let sections = match media_type.as_str() {
        "text/plain" | "text/markdown" | "text/x-markdown" => extract_plain_text(text)?,
        "text/html" | "application/xhtml+xml" | "text/xml" | "application/xml" => {
            extract_html(text)?
        }
        "application/json" | "text/json" => {
            let value: serde_json::Value = serde_json::from_str(text)
                .map_err(|error| format!("JSON source is invalid: {error}"))?;
            vec![ExtractedSection {
                heading: Some("JSON document".to_string()),
                anchor: None,
                text: serde_json::to_string_pretty(&value)
                    .map_err(|error| format!("JSON source could not be normalized: {error}"))?,
            }]
        }
        _ => {
            return Err(format!(
                "Unsupported source content type for extraction: {media_type}"
            ))
        }
    };

    let character_count = sections
        .iter()
        .map(|section| section.text.chars().count())
        .sum();
    if character_count > MAX_EXTRACTED_CHARS {
        return Err(format!(
            "Extracted text exceeds the {MAX_EXTRACTED_CHARS}-character limit"
        ));
    }
    if sections
        .iter()
        .all(|section| section.text.trim().is_empty())
    {
        return Err("No readable text was found in the source document".to_string());
    }

    Ok(ExtractedDocument {
        format: "crai-extracted-sections-v1".to_string(),
        source_sha256,
        character_count,
        sections,
    })
}

fn extract_plain_text(input: &str) -> Result<Vec<ExtractedSection>, String> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let mut sections = Vec::new();
    let mut current = Vec::new();
    let mut heading: Option<String> = None;
    let mut anchor: Option<String> = None;

    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                sections.push(ExtractedSection {
                    heading: heading.take(),
                    anchor: anchor.take(),
                    text: current.join("\n").trim().to_string(),
                });
                current.clear();
            }
            continue;
        }
        if let Some(markdown_heading) = trimmed.strip_prefix('#') {
            let candidate = markdown_heading.trim_start_matches('#').trim();
            if !candidate.is_empty() {
                if !current.is_empty() {
                    sections.push(ExtractedSection {
                        heading: heading.take(),
                        anchor: anchor.take(),
                        text: current.join("\n").trim().to_string(),
                    });
                    current.clear();
                }
                heading = Some(candidate.to_string());
                anchor = Some(slugify_heading(candidate));
                continue;
            }
        }
        current.push(trimmed.to_string());
    }

    if !current.is_empty() || heading.is_some() {
        sections.push(ExtractedSection {
            heading,
            anchor,
            text: current.join("\n").trim().to_string(),
        });
    }
    if sections.is_empty() {
        return Err("No readable text was found in the source document".to_string());
    }
    Ok(sections)
}

fn slugify_heading(heading: &str) -> String {
    let mut slug = String::new();
    let mut previous_separator = false;
    for character in heading.chars().flat_map(char::to_lowercase) {
        if character.is_alphanumeric() || character == '_' {
            slug.push(character);
            previous_separator = false;
        } else if !previous_separator && !slug.is_empty() {
            slug.push('-');
            previous_separator = true;
        }
    }
    slug.trim_matches('-').to_string()
}

fn extract_html(input: &str) -> Result<Vec<ExtractedSection>, String> {
    let mut sections = Vec::new();
    let mut current_text = String::new();
    let mut current_heading: Option<String> = None;
    let mut current_anchor: Option<String> = None;
    let mut heading_buffer: Option<String> = None;
    let mut skip_tag: Option<String> = None;
    let mut position = 0;

    while position < input.len() {
        let rest = &input[position..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                position += end + 3;
                continue;
            }
            break;
        }
        if let Some(open) = rest.find('<') {
            if skip_tag.is_none() {
                append_html_text(
                    &mut current_text,
                    &mut heading_buffer,
                    &decode_entities(&rest[..open]),
                );
            }
            position += open;
            let Some(close) = input[position..].find('>') else {
                break;
            };
            let raw_tag = input[position + 1..position + close].trim();
            position += close + 1;
            let closing = raw_tag.starts_with('/');
            let tag_body = raw_tag.trim_start_matches('/').trim();
            let tag_name = tag_body
                .split(|character: char| character.is_whitespace() || character == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            if skip_tag.is_some() {
                if closing && skip_tag.as_deref() == Some(tag_name.as_str()) {
                    skip_tag = None;
                }
                continue;
            }
            if !closing && matches!(tag_name.as_str(), "script" | "style" | "noscript" | "svg") {
                skip_tag = Some(tag_name);
                continue;
            }

            if !closing {
                let is_heading =
                    matches!(tag_name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
                if is_heading {
                    flush_html_section(
                        &mut sections,
                        &mut current_text,
                        current_heading.take(),
                        current_anchor.take(),
                    );
                    heading_buffer = Some(String::new());
                }
                if let Some(anchor) =
                    attribute_value(tag_body, "id").or_else(|| attribute_value(tag_body, "name"))
                {
                    current_anchor = Some(anchor);
                }
            } else if matches!(tag_name.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                if let Some(value) = heading_buffer.take() {
                    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !value.is_empty() {
                        current_heading = Some(value);
                    }
                }
            } else if matches!(
                tag_name.as_str(),
                "p" | "div" | "li" | "pre" | "br" | "tr" | "section" | "article"
            ) {
                current_text.push('\n');
            }
        } else {
            if skip_tag.is_none() {
                append_html_text(
                    &mut current_text,
                    &mut heading_buffer,
                    &decode_entities(rest),
                );
            }
            break;
        }
    }

    flush_html_section(
        &mut sections,
        &mut current_text,
        current_heading,
        current_anchor,
    );
    if sections.is_empty() {
        return Err("No readable text was found in the HTML source".to_string());
    }
    Ok(sections)
}

fn flush_html_section(
    sections: &mut Vec<ExtractedSection>,
    text: &mut String,
    heading: Option<String>,
    anchor: Option<String>,
) {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !normalized.is_empty() {
        sections.push(ExtractedSection {
            heading,
            anchor,
            text: normalized,
        });
    }
    text.clear();
}

fn append_html_text(target: &mut String, heading: &mut Option<String>, value: &str) {
    if let Some(buffer) = heading.as_mut() {
        buffer.push_str(value);
    } else {
        target.push_str(value);
    }
}

fn attribute_value(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && (bytes[index].is_ascii_alphanumeric()
                || bytes[index] == b'-'
                || bytes[index] == b'_')
        {
            index += 1;
        }
        if start == index {
            index += 1;
            continue;
        }
        let key = &tag[start..index];
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() || bytes[index] != b'=' {
            continue;
        }
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let quote = bytes[index];
        let value = if quote == b'\'' || quote == b'"' {
            index += 1;
            let value_start = index;
            while index < bytes.len() && bytes[index] != quote {
                index += 1;
            }
            let value = tag[value_start..index].to_string();
            index = (index + 1).min(bytes.len());
            value
        } else {
            let value_start = index;
            while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            tag[value_start..index].trim_end_matches('/').to_string()
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
    None
}

fn decode_entities(input: &str) -> String {
    input
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

#[cfg(test)]
mod tests {
    #[test]
    fn decodes_utf8_and_utf16_bom_sources() {
        assert_eq!(
            decode_text_source(&[0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap(),
            "hi"
        );
        assert_eq!(
            decode_text_source(&[0xFF, 0xFE, b'h', 0, b'i', 0]).unwrap(),
            "hi"
        );
        assert_eq!(
            decode_text_source(&[0xFE, 0xFF, 0, b'h', 0, b'i']).unwrap(),
            "hi"
        );
    }

    #[test]
    fn refuses_to_silently_treat_bomless_utf16_as_utf8() {
        let little = decode_text_source(&[b'h', 0, b'i', 0, b'!', 0]).unwrap_err();
        let big = decode_text_source(&[0, b'h', 0, b'i', 0, b'!']).unwrap_err();
        assert!(little.contains("UTF-16LE without BOM"));
        assert!(big.contains("UTF-16BE without BOM"));
    }

    #[test]
    fn reports_invalid_encoding_byte_offsets_without_guessing_legacy_pages() {
        let utf8 = decode_text_source(&[b'a', 0xFF, b'b']).unwrap_err();
        assert!(utf8.contains("byte offset 1"));
        assert!(utf8.contains("legacy code page was not guessed"));
        let odd_utf16 = decode_text_source(&[0xFF, 0xFE, b'a', 0, b'b']).unwrap_err();
        assert!(odd_utf16.contains("byte offset 4"));
        let invalid_surrogate = decode_text_source(&[0xFF, 0xFE, 0x00, 0xD8]).unwrap_err();
        assert!(invalid_surrogate.contains("surrogate"));
    }

    use super::*;

    #[test]
    fn rejects_pdf_and_zip_office_payloads_explicitly() {
        let pdf = extract_document(b"%PDF-1.7", "application/pdf").unwrap_err();
        assert!(pdf.contains("PDF extraction is not enabled"));

        let docx = extract_document(
            b"PK\x03\x04",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )
        .unwrap_err();
        assert!(docx.contains("ZIP-based Office extraction is not enabled"));
    }

    #[test]
    fn extracts_markdown_headings_and_paragraphs() {
        let result = extract_document(
            b"# Overview\nIntro text.\n\n## Details\nMore text.",
            "text/markdown; charset=utf-8",
        )
        .unwrap();
        assert_eq!(result.sections.len(), 2);
        assert_eq!(result.sections[0].heading.as_deref(), Some("Overview"));
        assert_eq!(result.sections[1].heading.as_deref(), Some("Details"));
    }

    #[test]
    fn markdown_heading_generates_stable_anchor_slug() {
        let result = extract_document(
            b"# Active Directory / Kerberos\nTickets are used.",
            "text/markdown",
        )
        .unwrap();
        assert_eq!(
            result.sections[0].anchor.as_deref(),
            Some("active-directory-kerberos")
        );
    }

    #[test]
    fn extracts_html_without_script_or_style_content() {
        let result = extract_document(
            br#"<html><body><h1 id="intro">Intro</h1><p>Hello &amp; welcome</p><script>secret()</script></body></html>"#,
            "text/html",
        ).unwrap();
        assert_eq!(result.sections.len(), 1);
        assert_eq!(result.sections[0].heading.as_deref(), Some("Intro"));
        assert_eq!(result.sections[0].anchor.as_deref(), Some("intro"));
        assert!(result.sections[0].text.contains("Hello & welcome"));
        assert!(!result.sections[0].text.contains("secret"));
    }

    #[test]
    fn sniffs_textual_documents_when_server_uses_octet_stream() {
        let result = extract_document(
            b"<html><body><p>Detected HTML</p></body></html>",
            "application/octet-stream",
        )
        .unwrap();
        assert!(result.sections[0].text.contains("Detected HTML"));
    }

    #[test]
    fn extracts_json_as_normalized_source_content() {
        let result = extract_document(
            br#"{ "service": "CRAI", "enabled": true }"#,
            "application/json",
        )
        .unwrap();
        assert_eq!(result.sections[0].heading.as_deref(), Some("JSON document"));
        assert!(result.sections[0].text.contains("\"service\""));
    }

    #[test]
    fn rejects_binary_and_unsupported_content_types() {
        assert!(extract_document(&[0xff, 0xfe], "text/plain").is_err());
        assert!(extract_document(b"data", "application/pdf").is_err());
    }
}
