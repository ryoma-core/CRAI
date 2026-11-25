use crate::response_planner::{ResponseMode, ResponsePlan};
use serde_json::{json, Value};

fn instructions_for(plan: &ResponsePlan) -> &'static str {
    match plan.mode {
        ResponseMode::Simple => {
            r#"
[RESPONSE STRATEGY: SIMPLE]

- Answer the user's actual question directly.
- Keep the explanation concise.
- Avoid unnecessary sections and repetition.
- Include important qualifications when necessary.
"#
        }

        ResponseMode::Technical => {
            r#"
[RESPONSE STRATEGY: TECHNICAL]

- Explain the relevant technical concepts accurately.
- Describe how the mechanism works internally.
- Distinguish confirmed facts from assumptions.
- Include practical code or commands when useful.
- Explain important memory, ownership, lifetime,
  concurrency, and performance implications when relevant.
- Do not invent APIs, commands, or implementation details.
"#
        }

        ResponseMode::DeepAnalysis => {
            r#"
[RESPONSE STRATEGY: DEEP ANALYSIS]

- Analyze the question systematically and in sufficient depth.
- Preserve the user's requested structure and numbered sections.
- Explain symptoms, direct causes, underlying mechanisms,
  and root causes where applicable.
- Include concrete examples and verification methods.
- Compare alternatives and explain relevant trade-offs.
- Check that every requested topic has been addressed.
- Avoid repetitive explanations and unsupported conclusions.
- Do not stop after discussing only the first few requested items.
"#
        }

        ResponseMode::LongDocument => {
            r#"
[RESPONSE STRATEGY: LONG DOCUMENT]

- Produce a complete, structured technical document.
- Establish a logical hierarchy of headings and subsections.
- Preserve all explicitly requested topics and requirements.
- Explain concepts, architecture, dependencies, and workflows.
- Include implementation details and verification procedures
  where relevant.
- Check the requested outline for missing sections before
  finalizing the response.
- Prioritize completeness and correctness over brevity.
- Do not fabricate details to fill gaps.
"#
        }
    }
}

pub fn apply_to_payload(payload: &mut Value, plan: &ResponsePlan) -> Result<(), String> {
    let messages = payload
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| "Chat payload has no valid messages array".to_string())?;

    let system_message = messages
        .iter_mut()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .ok_or_else(|| "System message not found".to_string())?;

    let existing_prompt = system_message
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "System message content must be a string".to_string())?
        .to_string();

    let mut response_prompt = String::from(instructions_for(plan));

    if plan.require_structure {
        response_prompt.push_str(
            "\n\n[STRUCTURE REQUIREMENT]\n\
             Use headings or numbered sections when appropriate. \
             Follow the structure requested by the user.\n",
        );
    }

    if plan.require_completeness_check {
        response_prompt.push_str(
            "\n\n[COMPLETENESS REQUIREMENT]\n\
             Before finalizing, verify that all requested topics \
             and sections have been addressed. \
             If the answer cannot cover everything, explicitly \
             identify what remains incomplete. \
             Do not claim completion when required content is missing.\n",
        );
    }

    response_prompt.push_str(
        r#"

[READABLE OUTPUT CONTRACT]
- Start with a short direct conclusion in one compact paragraph.
- Prefer short paragraphs of two to four sentences.
- Use headings only when they materially improve navigation.
- Avoid decorative Markdown, repeated headings, excessive bold text, and long bullet lists.
- Do not prefix ordinary paragraphs with '#', '*', or '-'.
- Use a list only for genuinely enumerable steps, alternatives, or properties.
- Preserve code blocks, commands, exact technical identifiers, and requested structure.
- Apply the same readability rules in Korean and English.
- Never shorten an answer by omitting a requested requirement.
"#,
    );
    system_message["content"] = json!(format!(
        "{existing_prompt}\n\n[CRAI RESPONSE PLANNER]\n{response_prompt}"
    ));

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_plan(mode: ResponseMode) -> ResponsePlan {
        let (max_tokens, require_structure, require_completeness_check) = match mode {
            ResponseMode::Simple => (24_576, false, false),
            ResponseMode::Technical => (24_576, true, false),
            ResponseMode::DeepAnalysis => (24_576, true, true),
            ResponseMode::LongDocument => (24_576, true, true),
        };

        ResponsePlan {
            mode,
            max_tokens,
            require_structure,
            require_completeness_check,
        }
    }

    #[test]
    fn simple_prompt_is_injected() {
        let mut payload = json!({
            "messages": [
                {
                    "role": "system",
                    "content": "Permanent system prompt"
                },
                {
                    "role": "user",
                    "content": "Hello"
                }
            ]
        });

        let plan = make_plan(ResponseMode::Simple);

        apply_to_payload(&mut payload, &plan).unwrap();

        let prompt = payload["messages"][0]["content"].as_str().unwrap();

        assert!(prompt.contains("Permanent system prompt"));
        assert!(prompt.contains("RESPONSE STRATEGY: SIMPLE"));
    }

    #[test]
    fn deep_analysis_includes_completeness_requirement() {
        let mut payload = json!({
            "messages": [
                {
                    "role": "system",
                    "content": "Permanent system prompt"
                }
            ]
        });

        let plan = make_plan(ResponseMode::DeepAnalysis);

        apply_to_payload(&mut payload, &plan).unwrap();

        let prompt = payload["messages"][0]["content"].as_str().unwrap();

        assert!(prompt.contains("DEEP ANALYSIS"));
        assert!(prompt.contains("COMPLETENESS REQUIREMENT"));
    }

    #[test]
    fn existing_user_messages_are_preserved() {
        let mut payload = json!({
            "messages": [
                {
                    "role": "system",
                    "content": "System"
                },
                {
                    "role": "user",
                    "content": "Explain Rust ownership"
                }
            ]
        });

        let plan = make_plan(ResponseMode::Technical);

        apply_to_payload(&mut payload, &plan).unwrap();

        assert_eq!(payload["messages"][1]["content"], "Explain Rust ownership");
    }

    #[test]
    fn korean_and_english_queries_receive_the_same_readability_contract() {
        for question in [
            "Global Catalog와 Partial Attribute Set의 차이를 설명해 줘.",
            "Explain the difference between Global Catalog and Partial Attribute Set.",
        ] {
            let mut payload = json!({
                "messages": [
                    {"role":"system","content":"Permanent system prompt"},
                    {"role":"user","content":question}
                ]
            });
            apply_to_payload(
                &mut payload,
                &ResponsePlan {
                    mode: ResponseMode::Technical,
                    max_tokens: 4096,
                    require_structure: true,
                    require_completeness_check: false,
                },
            )
            .unwrap();
            let prompt = payload["messages"][0]["content"].as_str().unwrap();
            assert!(prompt.contains("READABLE OUTPUT CONTRACT"));
            assert!(!prompt.contains("\\\n"));
            assert!(prompt.contains("\n- Start with a short direct conclusion"));
            assert!(prompt.contains("short direct conclusion"));
            assert!(prompt.contains("two to four sentences"));
            assert_eq!(payload["messages"][1]["content"], question);
        }
    }

    #[test]
    fn missing_system_message_returns_error() {
        let mut payload = json!({
            "messages": [
                {
                    "role": "user",
                    "content": "Hello"
                }
            ]
        });

        let plan = make_plan(ResponseMode::Simple);

        assert!(apply_to_payload(&mut payload, &plan).is_err());
    }
}
