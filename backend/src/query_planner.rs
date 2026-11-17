/// Conservative query decomposition for explicit multi-part requests.
///
/// The full user question is always searched first. Decomposition only adds
/// clearly enumerated or bulleted items, avoiding speculative paraphrases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryPlan {
    pub queries: Vec<String>,
    pub decomposed: bool,
}

impl QueryPlan {
    pub fn from_question(question: &str) -> Self {
        const MAX_SUBQUERIES: usize = 3;

        let primary = question.trim();
        if primary.is_empty() {
            return Self {
                queries: Vec::new(),
                decomposed: false,
            };
        }

        let mut subqueries = Vec::new();

        for line in question.lines() {
            let item = extract_list_item(line);
            let Some(item) = item else {
                continue;
            };

            if item.chars().count() < 3
                || item.eq_ignore_ascii_case(primary)
                || subqueries
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(&item))
            {
                continue;
            }

            subqueries.push(item);
            if subqueries.len() == MAX_SUBQUERIES {
                break;
            }
        }

        let decomposed = !subqueries.is_empty();
        let mut queries = vec![primary.to_string()];
        queries.extend(subqueries);

        Self {
            queries,
            decomposed,
        }
    }
}

fn extract_list_item(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let without_marker = if let Some(rest) = trimmed
        .strip_prefix("• ")
        .or_else(|| trimmed.strip_prefix("- "))
        .or_else(|| trimmed.strip_prefix("* "))
    {
        rest
    } else {
        let digit_count = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).count();
        if digit_count == 0 {
            return None;
        }

        let rest = &trimmed[digit_count..];
        if let Some(rest) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            rest
        } else {
            return None;
        }
    };

    let item = without_marker.trim();
    (!item.is_empty()).then(|| item.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_full_question_as_primary_query() {
        let question = "Rust 메모리 모델을 설명해 줘.";
        let plan = QueryPlan::from_question(question);
        assert_eq!(plan.queries, vec![question]);
        assert!(!plan.decomposed);
    }

    #[test]
    fn decomposes_explicit_numbered_items() {
        let question = "다음을 비교해 줘.\n1. Rust ownership\n2. C++ RAII\n3. borrow checker";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries.len(), 4);
        assert_eq!(plan.queries[0], question);
        assert_eq!(
            plan.queries[1..],
            ["Rust ownership", "C++ RAII", "borrow checker"]
        );
        assert!(plan.decomposed);
    }

    #[test]
    fn decomposes_bulleted_items_and_ignores_duplicates() {
        let question = "비교해 줘.\n- BM25\n- Vector Search\n- bm25";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries[0], question);
        assert_eq!(plan.queries[1..], ["BM25", "Vector Search"]);
        assert_eq!(plan.queries.len(), 3);
        assert!(plan.decomposed);
    }

    #[test]
    fn limits_subqueries_to_three() {
        let question = "분석해 줘.\n1. A 항목\n2. B 항목\n3. C 항목\n4. D 항목";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries.len(), 4);
        assert!(!plan.queries.iter().any(|query| query == "D 항목"));
    }

    #[test]
    fn ignores_non_list_lines() {
        let question = "설명해 줘.\nRust ownership\nC++ RAII";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries.len(), 1);
        assert!(!plan.decomposed);
    }
}
