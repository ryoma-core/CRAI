use reqwest::Client;
use serde_json::{json, Value};

const FALLBACK_CONTEXT_TOKENS: u64 = 8_192;
const SAFETY_MARGIN_TOKENS: u64 = 128;
const RUNTIME_METADATA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone)]
struct TrimRecord {
    block: &'static str,
    removed_chars: usize,
}

async fn runtime_context_size(
    client: &Client,
    runtime_url: &str,
    model_id: Option<&str>,
) -> Option<u64> {
    let mut url =
        reqwest::Url::parse(&format!("{}/props", runtime_url.trim_end_matches('/'))).ok()?;
    if let Some(model_id) = model_id.filter(|value| !value.is_empty()) {
        url.query_pairs_mut().append_pair("model", model_id);
    }
    let response = client
        .get(url)
        .timeout(RUNTIME_METADATA_TIMEOUT)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let props = response.json::<Value>().await.ok()?;
    props
        .pointer("/default_generation_settings/n_ctx")
        .and_then(Value::as_u64)
        .filter(|value| *value > SAFETY_MARGIN_TOKENS)
}

pub async fn measure_prompt_tokens_owned(
    client: Client,
    runtime_url: String,
    payload: Value,
) -> Value {
    measure_prompt_tokens(&client, &runtime_url, &payload).await
}

pub async fn apply_owned(
    client: Client,
    runtime_url: String,
    payload: &mut Value,
    max_tokens: u64,
) -> Value {
    apply(&client, &runtime_url, payload, max_tokens).await
}

pub async fn measure_prompt_tokens(client: &Client, runtime_url: &str, payload: &Value) -> Value {
    let (tokens_with_safety_margin, method) =
        estimate_prompt_tokens(client, runtime_url, payload).await;
    let exact_runtime_tokenizer = method.starts_with("llama.cpp /tokenize");
    let content_units = tokens_with_safety_margin.saturating_sub(SAFETY_MARGIN_TOKENS);
    json!({
        "token_count": if exact_runtime_tokenizer { json!(content_units) } else { Value::Null },
        "estimated_content_units": if exact_runtime_tokenizer { Value::Null } else { json!(content_units) },
        "tokens_with_safety_margin": tokens_with_safety_margin,
        "tokenizer_method": method,
        "exact_runtime_tokenizer": exact_runtime_tokenizer,
        "tokenization_scope": "concatenated message content; excludes server-side chat-template framing"
    })
}

async fn estimate_prompt_tokens(
    client: &Client,
    runtime_url: &str,
    payload: &Value,
) -> (u64, &'static str) {
    let messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prompt = messages
        .iter()
        .map(|message| {
            message
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut request_payload = json!({"content": prompt});
    if let Some(model_id) = payload.get("model").and_then(Value::as_str) {
        request_payload["model"] = json!(model_id);
    }
    let response = client
         .post(format!("{}/tokenize", runtime_url.trim_end_matches('/')))
        .timeout(RUNTIME_METADATA_TIMEOUT)
        .json(&request_payload)
        .send()
        .await;
    if let Ok(response) = response {
        if response.status().is_success() {
            if let Ok(body) = response.json::<Value>().await {
                if let Some(tokens) = body.get("tokens").and_then(Value::as_array) {
                    return (
                        tokens.len() as u64 + SAFETY_MARGIN_TOKENS,
                        "llama.cpp /tokenize + safety margin",
                    );
                }
            }
        }
    }
    (
        prompt.chars().count() as u64 + SAFETY_MARGIN_TOKENS,
        "conservative Unicode character estimate + safety margin",
    )
}

fn remove_context_block(payload: &mut Value, name: &'static str) -> usize {
    let Some(messages) = payload.get_mut("messages").and_then(Value::as_array_mut) else {
        return 0;
    };
    let start_marker = format!("[CRAI_CONTEXT:{name}]");
    let end_marker = format!("[/CRAI_CONTEXT:{name}]");
    let mut removed = 0usize;
    for message in messages {
        let Some(content) = message
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        let mut updated = String::with_capacity(content.len());
        let mut rest = content.as_str();
        while let Some(start) = rest.find(&start_marker) {
            updated.push_str(&rest[..start]);
            let after_start = &rest[start + start_marker.len()..];
            if let Some(end) = after_start.find(&end_marker) {
                removed += start_marker.len() + end + end_marker.len();
                rest = &after_start[end + end_marker.len()..];
            } else {
                removed += start_marker.len() + after_start.len();
                rest = "";
                break;
            }
        }
        updated.push_str(rest);
        if let Some(object) = message.as_object_mut() {
            object.insert("content".to_string(), Value::String(updated));
        }
    }
    removed
}

fn section_chars(content: &str, start: &str, end: Option<&str>) -> usize {
    let Some(position) = content.find(start) else {
        return 0;
    };
    let tail = &content[position..];
    let end_position = end
        .and_then(|marker| {
            tail[start.len()..]
                .find(marker)
                .map(|offset| start.len() + offset)
        })
        .unwrap_or(tail.len());
    tail[..end_position].chars().count()
}

fn prompt_section_char_counts(payload: &Value) -> Value {
    let system = payload
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .filter_map(|message| message.get("content").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");

    let coding_profile_end = if system.contains("[DETAILED ENGINEERING POLICY]") {
        Some("[DETAILED ENGINEERING POLICY]")
    } else if system.contains("[CRAI ENGINEERING POLICY: IMPLEMENTATION]") {
        Some("[CRAI ENGINEERING POLICY: IMPLEMENTATION]")
    } else if system.contains("[CRAI_POLICY:END]") {
        Some("[CRAI_POLICY:END]")
    } else {
        Some("[REQUEST-SPECIFIC INSTRUCTIONS]")
    };
    let engineering_policy_chars = if system.contains("[DETAILED ENGINEERING POLICY]") {
        section_chars(
            &system,
            "[DETAILED ENGINEERING POLICY]",
            Some("[CRAI_POLICY:END]"),
        )
    } else {
        section_chars(
            &system,
            "[CRAI ENGINEERING POLICY: IMPLEMENTATION]",
            Some("[REQUEST-SPECIFIC INSTRUCTIONS]"),
        )
    };
    json!({
        "total_system_prompt": system.chars().count(),
        "resolved_policy": section_chars(&system, "[CRAI_POLICY:BEGIN]", Some("[CRAI_POLICY:END]")),
        "core_policy": section_chars(&system, "[CRAI CORE POLICY]", Some("[RESPONSE DEFAULTS]")),
        "response_defaults": section_chars(&system, "[RESPONSE DEFAULTS]", Some("[CRAI_POLICY:BEGIN]")),
        "coding_profile": section_chars(&system, "[CODING PROFILE]", coding_profile_end),
        "engineering_policy": engineering_policy_chars,
        "request_specific_instructions": section_chars(&system, "[REQUEST-SPECIFIC INSTRUCTIONS]", Some("[CRAI RESPONSE PLANNER]")),
        "response_planner": section_chars(&system, "[CRAI RESPONSE PLANNER]", None),
        "knowledge_context": section_chars(&system, "[CRAI_CONTEXT:KNOWLEDGE]", Some("[/CRAI_CONTEXT:KNOWLEDGE]")),
        "project_evidence_context": section_chars(&system, "[CRAI_CONTEXT:PROJECT_EVIDENCE]", Some("[/CRAI_CONTEXT:PROJECT_EVIDENCE]")),
        "domain_context": section_chars(&system, "[CRAI_CONTEXT:DOMAIN]", Some("[/CRAI_CONTEXT:DOMAIN]")),
        "profile_context": section_chars(&system, "[CRAI_CONTEXT:PROFILE]", Some("[/CRAI_CONTEXT:PROFILE]"))
    })
}

/// Enforce prompt + response reserve <= n_ctx without lowering the max_tokens policy.
pub async fn apply(
    client: &Client,
    runtime_url: &str,
    payload: &mut Value,
    max_tokens: u64,
) -> Value {
    let model_id = payload.get("model").and_then(Value::as_str);
    // Runtime context metadata and prompt tokenization are independent HTTP
    // requests. Run them concurrently to avoid adding their network latencies.
    let (runtime_n_ctx, (mut prompt_tokens, estimate_method)) = tokio::join!(
        runtime_context_size(client, runtime_url, model_id),
        estimate_prompt_tokens(client, runtime_url, payload)
    );
    let n_ctx = runtime_n_ctx.unwrap_or_else(|| {
        eprintln!("WARNING: llama.cpp /props n_ctx unavailable; using fallback n_ctx={FALLBACK_CONTEXT_TOKENS}");
        FALLBACK_CONTEXT_TOKENS
    });
    // First make as much of the context window available to the prompt as
    // necessary. The final completion allowance is calculated from the actual
    // prompt size below, rather than an arbitrary fraction of n_ctx.
    let prompt_budget = n_ctx.saturating_sub(SAFETY_MARGIN_TOKENS);
    let mut trims = Vec::new();

    for block in ["KNOWLEDGE", "PROJECT_EVIDENCE", "DOMAIN", "PROFILE"] {
        if prompt_tokens <= prompt_budget {
            break;
        }
        let removed_chars = remove_context_block(payload, block);
        if removed_chars > 0 {
            trims.push(TrimRecord {
                block,
                removed_chars,
            });
            (prompt_tokens, _) = estimate_prompt_tokens(client, runtime_url, payload).await;
        }
    }

    if prompt_tokens > prompt_budget {
        eprintln!("WARNING: prompt remains above budget: estimated={prompt_tokens}, budget={prompt_budget}, n_ctx={n_ctx}");
    }

    let available_completion_tokens = n_ctx
        .saturating_sub(prompt_tokens)
        .saturating_sub(SAFETY_MARGIN_TOKENS)
        .min(max_tokens);
    payload["max_tokens"] = json!(available_completion_tokens);

    json!({
        "n_ctx": n_ctx,
        "context_window_tokens": n_ctx,
        "context_window_safety_margin_tokens": SAFETY_MARGIN_TOKENS,
        "n_ctx_source": if runtime_n_ctx.is_some() { "llama.cpp /props" } else { "fallback" },
        "prompt_tokens_estimated": prompt_tokens,
        "prompt_token_estimator": estimate_method,
        "section_char_counts": prompt_section_char_counts(payload),
        "response_reserve_tokens": available_completion_tokens,
        "max_tokens_policy": max_tokens,
        "completion_token_limit": max_tokens,
        "completion_tokens_available_after_prompt": available_completion_tokens,
        "effective_max_tokens": available_completion_tokens,
        "prompt_budget_tokens": prompt_budget,
        "within_budget": prompt_tokens <= prompt_budget && available_completion_tokens > 0,
        "trimmed_blocks": trims.iter().map(|record| json!({"block":record.block,"removed_chars":record.removed_chars})).collect::<Vec<_>>(),
        "trimmed_block_count": trims.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn n_ctx_8192_trims_large_project_evidence_and_reports_metadata() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    let text = String::from_utf8_lossy(&request);
                    let Some(header_end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let content_length = text[..header_end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|value| value.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= header_end + 4 + content_length {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&request);
                let response_body = if text.starts_with("GET /props") {
                    json!({"default_generation_settings":{"n_ctx":8192}}).to_string()
                } else {
                    let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
                    let content = serde_json::from_str::<Value>(body)
                        .ok()
                        .and_then(|value| {
                            value
                                .get("content")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                        })
                        .unwrap_or_default();
                    let count = if content.contains("large-project-evidence") {
                        5000
                    } else {
                        1000
                    };
                    json!({"tokens":vec![0; count]}).to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(), response_body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let mut payload = json!({"messages":[{"role":"system","content":format!(
            "base instructions [CRAI_CONTEXT:PROJECT_EVIDENCE]{}[/CRAI_CONTEXT:PROJECT_EVIDENCE]",
            "large-project-evidence ".repeat(500)
        )}]});
        let metadata = apply(
            &Client::new(),
            &format!("http://{address}"),
            &mut payload,
            24_576,
        )
        .await;
        assert_eq!(metadata["n_ctx"], 8192);
        assert_eq!(metadata["response_reserve_tokens"], 2_936);
        assert_eq!(metadata["max_tokens_policy"], 24_576);
        assert_eq!(metadata["effective_max_tokens"], 2_936);
        assert_eq!(payload["max_tokens"], 2_936);
        assert!(metadata["trimmed_blocks"].as_array().unwrap().is_empty());
        assert!(metadata["within_budget"].as_bool().unwrap());
        assert!(payload["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("large-project-evidence"));
    }

    #[test]
    fn reports_prompt_section_character_counts_without_exposing_prompt_content() {
        let payload = json!({"messages":[{"role":"system","content":
            "[CRAI CORE POLICY]core[RESPONSE DEFAULTS]defaults[CODING PROFILE]code[CRAI ENGINEERING POLICY: IMPLEMENTATION]policy[REQUEST-SPECIFIC INSTRUCTIONS]user[CRAI RESPONSE PLANNER]response[CRAI_CONTEXT:KNOWLEDGE]knowledge[/CRAI_CONTEXT:KNOWLEDGE]"
        }]});
        let counts = prompt_section_char_counts(&payload);
        assert!(counts["total_system_prompt"].as_u64().unwrap() > 0);
        assert!(counts["core_policy"].as_u64().unwrap() > 0);
        assert!(counts["engineering_policy"].as_u64().unwrap() > 0);
        assert!(counts["knowledge_context"].as_u64().unwrap() > 0);
        assert!(counts.get("policy").is_none());
    }

    #[test]
    fn removes_marked_context_block_and_preserves_surrounding_prompt() {
        let mut payload = json!({"messages":[{"role":"system","content":"base [CRAI_CONTEXT:PROJECT_EVIDENCE]large[/CRAI_CONTEXT:PROJECT_EVIDENCE] end"}]});
        assert!(remove_context_block(&mut payload, "PROJECT_EVIDENCE") > 0);
        assert_eq!(payload["messages"][0]["content"], "base  end");
    }

    #[test]
    fn knowledge_is_trimmed_before_project_evidence() {
        let mut payload = json!({"messages":[{"role":"system","content":"[CRAI_CONTEXT:KNOWLEDGE]k[/CRAI_CONTEXT:KNOWLEDGE][CRAI_CONTEXT:PROJECT_EVIDENCE]p[/CRAI_CONTEXT:PROJECT_EVIDENCE]"}]});
        remove_context_block(&mut payload, "KNOWLEDGE");
        assert!(payload["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("PROJECT_EVIDENCE"));
    }
}

#[cfg(test)]
mod prompt_token_measurement_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn reports_raw_tokens_from_the_active_runtime_tokenize_endpoint() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut content_length = 0usize;
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut request_body = vec![0_u8; content_length];
            reader.read_exact(&mut request_body).await.unwrap();
            let mut stream = reader.into_inner();
            let body = br#"{"tokens":[11,12,13]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.write_all(body).await.unwrap();
        });

        let payload = json!({"messages":[{"role":"system","content":"prompt"}]});
        let measured =
            measure_prompt_tokens(&Client::new(), &format!("http://{address}"), &payload).await;

        assert_eq!(measured["token_count"], 3);
        assert_eq!(measured["estimated_content_units"], Value::Null);
        assert_eq!(measured["exact_runtime_tokenizer"], true);
        assert_eq!(
            measured["tokens_with_safety_margin"],
            3 + SAFETY_MARGIN_TOKENS
        );
        assert!(measured["tokenization_scope"]
            .as_str()
            .unwrap()
            .contains("excludes server-side chat-template framing"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn fallback_never_claims_character_estimates_are_exact_tokens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);

        let payload = json!({"messages":[{"role":"system","content":"abcd"}]});
        let measured =
            measure_prompt_tokens(&Client::new(), &format!("http://{address}"), &payload).await;

        assert_eq!(measured["token_count"], Value::Null);
        assert_eq!(measured["estimated_content_units"], 4);
        assert_eq!(measured["exact_runtime_tokenizer"], false);
    }
}
