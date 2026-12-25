/// Conservative query decomposition for explicit multi-part requests.
///
/// The full user question is always searched first. Decomposition only adds
/// clearly enumerated or bulleted items, avoiding speculative paraphrases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryPlan {
    pub queries: Vec<String>,
    pub decomposed: bool,
    /// True when explicit list items were omitted by the bounded planner.
    pub truncated: bool,
}

impl QueryPlan {
    pub fn from_question(question: &str) -> Self {
        const MAX_SUBQUERIES: usize = 12;

        let primary = question.trim();
        if primary.is_empty() {
            return Self {
                queries: Vec::new(),
                decomposed: false,
                truncated: false,
            };
        }

        let mut subqueries = Vec::new();
        let mut truncated = false;

        // Explicit list items remain independent retrieval candidates.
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

            if subqueries.len() == MAX_SUBQUERIES {
                truncated = true;
                break;
            }
            subqueries.push(item);
        }

        // Also recognize explicitly ordered clauses in prose. This is deliberately
        // marker-driven: we do not ask a model to invent subgoals or infer order
        // from arbitrary conjunctions. The full question remains the first query.
        if !truncated {
            for item in extract_ordered_subgoals(primary) {
                if item.chars().count() < 3
                    || item.eq_ignore_ascii_case(primary)
                    || subqueries
                        .iter()
                        .any(|existing: &String| existing.eq_ignore_ascii_case(&item))
                {
                    continue;
                }
                if subqueries.len() == MAX_SUBQUERIES {
                    truncated = true;
                    break;
                }
                subqueries.push(item);
            }
        }

        let decomposed = !subqueries.is_empty();
        let mut queries = vec![primary.to_string()];
        queries.extend(subqueries);

        Self {
            queries,
            decomposed,
            truncated,
        }
    }
}

/// Explicit deterministic decomposition already supplies bounded retrieval queries.
/// In that case a second LLM intent pass is redundant and adds another serial model call.
pub fn should_run_llm_intent_analysis(complexity: u8, query_decomposed: bool) -> bool {
    complexity >= 2 && !query_decomposed
}

/// Query-aware retrieval policy. It adjusts candidate breadth without changing
/// query text or weakening evidence verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdaptiveRetrievalProfile {
    pub intent: &'static str,
    pub strategy: &'static str,
    pub complexity: u8,
    pub recommended_top_k: usize,
}

impl AdaptiveRetrievalProfile {
    pub fn for_question(question: &str, base_top_k: usize) -> Self {
        let q = question.to_lowercase();
        let diagnostic = [
            "why",
            "root cause",
            "diagnos",
            "troubleshoot",
            "오류",
            "원인",
            "장애",
            "분석",
        ]
        .iter()
        .any(|term| q.contains(term));
        let multi_hop =
            has_multi_hop_intent(question) || extract_ordered_subgoals(question).len() >= 2;
        let temporal_scope = [
            "timeline",
            "historical",
            "history",
            "as of",
            "valid from",
            "valid to",
            "since",
            "until",
            "언제",
            "시점",
            "기간",
            "과거",
            "변경 이력",
            "유효 기간",
        ]
        .iter()
        .any(|term| q.contains(term));
        let temporal_relation = ["before", "after", "이전", "이후"]
            .iter()
            .any(|term| q.contains(term));
        let temporal = temporal_scope || (temporal_relation && !multi_hop);
        let comparative = ["compare", "versus", " vs ", "차이", "비교", "trade-off"]
            .iter()
            .any(|term| q.contains(term));
        let implementation = [
            "implement",
            "code",
            "function",
            "struct",
            "구현",
            "코드",
            "함수",
            "컴파일",
        ]
        .iter()
        .any(|term| q.contains(term));
        let explicit_multi_part = QueryPlan::from_question(question).decomposed;
        let long = question.chars().count() > 420;
        let complexity = (diagnostic as u8)
            + (comparative as u8)
            + (temporal as u8)
            + (implementation as u8)
            + (explicit_multi_part as u8)
            + (multi_hop as u8)
            + (long as u8);

        let (intent, strategy, factor) = if diagnostic {
            ("diagnostic", "expanded_hybrid_candidates", 1.5)
        } else if multi_hop {
            ("multi_hop", "ordered_subgoal_multi_query_hybrid_rrf", 1.4)
        } else if temporal {
            ("temporal", "temporally_expanded_hybrid_candidates", 1.2)
        } else if explicit_multi_part || comparative {
            ("multi_part", "multi_query_hybrid_rrf", 1.3)
        } else if implementation {
            ("engineering", "expanded_hybrid_candidates", 1.25)
        } else if question.chars().count() < 80 {
            ("lookup", "focused_hybrid_candidates", 0.8)
        } else {
            ("general", "balanced_hybrid_candidates", 1.0)
        };
        // Intent chooses the retrieval strategy; independent complexity
        // signals increase candidate breadth without changing the strategy.
        // Cap the adjustment so a long/multi-part prompt cannot explode work.
        let complexity_factor = 1.0 + (complexity.saturating_sub(1).min(4) as f64 * 0.05);
        let recommended_top_k = ((base_top_k.clamp(8, 32) as f64) * factor * complexity_factor)
            .round()
            .clamp(8.0, 40.0) as usize;
        Self {
            intent,
            strategy,
            complexity,
            recommended_top_k,
        }
    }

    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "intent": self.intent,
            "strategy": self.strategy,
            "complexity": self.complexity,
            "recommended_top_k": self.recommended_top_k,
            "selection_scope": "candidate_budget_and_capability_routing_only; execution remains bounded by the existing hybrid retrieval channels"
        })
    }
}

/// Capability-aware retrieval routing plan.
///
/// BM25 remains the guaranteed lexical baseline. ANN is selected only when its
/// index is usable. Graph selection gates the bounded acquisition-context
/// enrichment pass. Temporal intent executes that pass with historical valid-time
/// intervals included. Symbol intent selects the bounded workspace semantic
/// symbol-search path when project context is available. Acquisition evidence is
/// a separate context pass, not a BM25/ANN candidate hit; the serialized contract
/// distinguishes executed channels from unavailable capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetrievalRoutePlan {
    pub recommended_channels: Vec<&'static str>,
    pub planned_only_channels: Vec<&'static str>,
    pub unavailable_channels: Vec<&'static str>,
    pub vector_channels: Vec<&'static str>,
    pub reasons: Vec<&'static str>,
}

impl RetrievalRoutePlan {
    pub fn for_question(
        question: &str,
        has_project_context: bool,
        primary_vector_available: bool,
        secondary_vector_available: bool,
    ) -> Self {
        let q = question.to_lowercase();
        let has_any = |terms: &[&str]| terms.iter().any(|term| q.contains(*term));

        let multi_hop =
            has_multi_hop_intent(question) || extract_ordered_subgoals(question).len() >= 2;
        let graph = multi_hop
            || has_any(&[
                "entity",
                "entities",
                "knowledge graph",
                "relationship",
                "relation",
                "connected",
                "연관",
                "관계",
                "엔티티",
                "개체",
                "연결",
            ]);
        let temporal_scope = has_any(&[
            "temporal",
            "historical",
            "history",
            "timeline",
            "when",
            "since",
            "until",
            "as of",
            "version history",
            "시점",
            "기간",
            "언제",
            "과거",
            "변경 이력",
            "유효 기간",
        ]);
        let temporal_relation = has_any(&["before", "after", "이전", "이후"]);
        // "after that" / "이후" can be an execution-order connector, not a
        // historical-time request. Prefer the explicit multi-hop interpretation
        // unless the question also contains a temporal-scope signal.
        let temporal = temporal_scope || (temporal_relation && !multi_hop);
        let symbol = has_project_context
            && (multi_hop
                || has_any(&[
                    "symbol",
                    "function",
                    "call graph",
                    "dependency",
                    "data flow",
                    "taint",
                    "code",
                    "implementation",
                    "심볼",
                    "함수",
                    "호출 그래프",
                    "의존성",
                    "데이터 흐름",
                    "코드",
                    "구현",
                    "테인트",
                ]));

        let mut recommended_channels = vec!["bm25"];
        let planned_only_channels = Vec::new();
        let mut unavailable_channels = Vec::new();
        let mut reasons = vec!["bm25_baseline"];

        let mut vector_channels = Vec::new();
        if primary_vector_available {
            vector_channels.push("primary_ann");
            reasons.push("primary_ann_index_usable");
        }
        if secondary_vector_available {
            vector_channels.push("secondary_ann");
            reasons.push("secondary_ann_index_usable");
        }
        if vector_channels.is_empty() {
            unavailable_channels.push("ann");
            reasons.push("ann_unavailable_bm25_fallback");
        } else {
            recommended_channels.push("ann");
        }

        if graph {
            recommended_channels.push("graph");
            reasons.push(if multi_hop {
                "multi_hop_dependency_path_intent"
            } else {
                "entity_or_relationship_intent"
            });
        }
        if temporal {
            recommended_channels.push("temporal");
            reasons.push("temporal_scope_intent");
        }
        if symbol {
            recommended_channels.push("symbol");
            reasons.push(if multi_hop {
                "multi_hop_project_path_intent"
            } else {
                "project_code_context"
            });
        }

        Self {
            recommended_channels,
            planned_only_channels,
            unavailable_channels,
            vector_channels,
            reasons,
        }
    }

    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "recommended_channels": self.recommended_channels,
            "planned_only_channels": self.planned_only_channels,
            "unavailable_channels": self.unavailable_channels,
            "vector_channels": self.vector_channels,
            "reasons": self.reasons,
            "execution_contract": {
                "bm25": "executed_by_hybrid_retriever",
                "ann": "primary_and_or_secondary_channels_executed_only_when_each_matching_index_is_usable",
                "graph": "conditionally_executed_by_acquisition_context_when_selected",
                "temporal": "executed_by_temporal_graph_validity_filter_when_selected",
                "symbol": "executed_by_bounded_workspace_semantic_symbol_search_when_selected"
            }
        })
    }
}

fn lowered_byte_to_original_byte(question: &str, lowered_offset: usize) -> Option<usize> {
    let mut lowered_bytes = 0usize;
    for (original_offset, ch) in question.char_indices() {
        if lowered_bytes == lowered_offset {
            return Some(original_offset);
        }
        lowered_bytes += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if lowered_bytes == lowered_offset {
            return Some(original_offset + ch.len_utf8());
        }
        if lowered_bytes > lowered_offset {
            return None;
        }
    }
    (lowered_bytes == lowered_offset).then_some(question.len())
}

fn extract_ordered_subgoals(question: &str) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "then ",
        "next ",
        "after that ",
        "subsequently ",
        "and then ",
        "그 다음",
        "그 후",
        "이후에는",
        "이후 ",
        "다음으로",
        "이를 바탕으로",
        "그 결과로",
    ];
    let lower = question.to_lowercase();
    let mut boundaries = Vec::<(usize, usize)>::new();
    for marker in MARKERS {
        let marker_lower = marker.to_lowercase();
        let mut offset = 0usize;
        while let Some(relative) = lower[offset..].find(&marker_lower) {
            let lowered_start = offset + relative;
            let lowered_end = lowered_start + marker_lower.len();
            if let (Some(start), Some(end)) = (
                lowered_byte_to_original_byte(question, lowered_start),
                lowered_byte_to_original_byte(question, lowered_end),
            ) {
                boundaries.push((start, end));
            }
            offset = lowered_end;
            if offset >= lower.len() {
                break;
            }
        }
    }
    boundaries.sort_unstable_by_key(|(start, _)| *start);
    boundaries.dedup_by_key(|(start, _)| *start);

    let mut clauses = Vec::new();
    for (index, (_, marker_end)) in boundaries.iter().enumerate() {
        let end = boundaries
            .get(index + 1)
            .map(|(start, _)| *start)
            .unwrap_or(question.len());
        if *marker_end >= end
            || end > question.len()
            || !question.is_char_boundary(*marker_end)
            || !question.is_char_boundary(end)
        {
            continue;
        }
        let mut clause = question[*marker_end..end].trim();
        clause = clause.trim_start_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, ':' | ',' | ';' | '.' | '-' | '>' | '→')
        });
        clause = clause.trim_end_matches([',', ';', '.']);
        if clause.chars().count() >= 3 {
            clauses.push(clause.to_string());
        }
    }
    clauses
}

fn has_multi_hop_intent(question: &str) -> bool {
    let q = question.to_lowercase();
    [
        "multi-hop",
        "multi hop",
        "dependency chain",
        "call chain",
        "trace through",
        "step by step",
        "end-to-end flow",
        "의존성 경로",
        "호출 경로",
        "호출 체인",
        "연쇄적으로",
        "순차적으로",
        "흐름을 추적",
        "경로를 따라",
        "그 다음",
        "그 후",
        "이후",
        "다음으로",
        "이를 바탕으로",
    ]
    .iter()
    .any(|marker| q.contains(marker))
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
        rest.strip_prefix(". ")
            .or_else(|| rest.strip_prefix(") "))?
    };

    let item = without_marker.trim();
    (!item.is_empty()).then(|| item.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_query_decomposition_skips_redundant_llm_intent_pass() {
        assert!(!should_run_llm_intent_analysis(3, true));
        assert!(!should_run_llm_intent_analysis(1, false));
        assert!(should_run_llm_intent_analysis(2, false));
    }


    #[test]
    fn route_plan_keeps_bm25_and_marks_ann_unavailable() {
        let plan = RetrievalRoutePlan::for_question("Rust ownership", false, false, false);
        assert_eq!(plan.recommended_channels, vec!["bm25"]);
        assert_eq!(plan.unavailable_channels, vec!["ann"]);
        assert!(plan.planned_only_channels.is_empty());
    }

    #[test]
    fn route_plan_selects_secondary_ann_when_primary_is_unavailable() {
        let plan = RetrievalRoutePlan::for_question("semantic lookup", false, false, true);
        assert!(plan.recommended_channels.contains(&"ann"));
        assert_eq!(plan.vector_channels, vec!["secondary_ann"]);
        assert!(!plan.unavailable_channels.contains(&"ann"));
        assert_eq!(
            plan.as_json()["execution_contract"]["ann"],
            "primary_and_or_secondary_channels_executed_only_when_each_matching_index_is_usable"
        );
    }

    #[test]
    fn route_plan_recommends_graph_and_temporal_for_scoped_questions() {
        let plan = RetrievalRoutePlan::for_question(
            "이 Entity의 과거 관계와 변경 이력을 확인해 줘",
            false,
            true,
            false,
        );
        assert!(plan.recommended_channels.contains(&"bm25"));
        assert!(plan.recommended_channels.contains(&"ann"));
        assert!(plan.recommended_channels.contains(&"graph"));
        assert!(plan.recommended_channels.contains(&"temporal"));
        assert!(plan.planned_only_channels.is_empty());
        assert_eq!(
            plan.as_json()["execution_contract"]["temporal"],
            "executed_by_temporal_graph_validity_filter_when_selected"
        );
    }

    #[test]
    fn route_plan_only_recommends_symbol_for_project_code_questions() {
        let without_project = RetrievalRoutePlan::for_question(
            "Rust 함수 호출 그래프를 분석해 줘",
            false,
            true,
            false,
        );
        assert!(!without_project.recommended_channels.contains(&"symbol"));

        let with_project = RetrievalRoutePlan::for_question(
            "Rust 함수 호출 그래프를 분석해 줘",
            true,
            true,
            false,
        );
        assert!(with_project.recommended_channels.contains(&"symbol"));
        assert!(!with_project.planned_only_channels.contains(&"symbol"));
        assert_eq!(
            with_project.as_json()["execution_contract"]["symbol"],
            "executed_by_bounded_workspace_semantic_symbol_search_when_selected"
        );
    }

    #[test]
    fn route_plan_json_distinguishes_recommendation_from_execution() {
        let plan = RetrievalRoutePlan::for_question("Entity 관계", false, true, false);
        let json = plan.as_json();
        assert_eq!(
            json["execution_contract"]["graph"],
            "conditionally_executed_by_acquisition_context_when_selected"
        );
        assert!(!plan.planned_only_channels.contains(&"graph"));
    }

    #[test]
    fn adaptive_retrieval_expands_diagnostic_and_focuses_short_lookup() {
        let diagnostic =
            AdaptiveRetrievalProfile::for_question("Rust 서버 장애의 root cause를 분석해 줘", 20);
        let lookup = AdaptiveRetrievalProfile::for_question("Rust", 20);
        assert_eq!(diagnostic.intent, "diagnostic");
        assert!(diagnostic.recommended_top_k > lookup.recommended_top_k);
        assert_eq!(lookup.intent, "lookup");
    }

    #[test]
    fn adaptive_retrieval_expands_temporal_questions() {
        let question = "Compare the system state before and after the migration timeline";
        let profile = AdaptiveRetrievalProfile::for_question(question, 16);
        assert_eq!(profile.intent, "temporal");
        assert_eq!(profile.strategy, "temporally_expanded_hybrid_candidates");
        assert!(profile.recommended_top_k > 16);
    }

    #[test]
    fn independent_complexity_signals_expand_candidate_budget() {
        let simple = AdaptiveRetrievalProfile::for_question("비교해 줘.\n- A\n- B", 20);
        let complex = AdaptiveRetrievalProfile::for_question(
            "비교해 줘. 장애 원인을 진단하고 이전 이후 변경 이력을 확인해.\n- A\n- B",
            20,
        );
        assert_eq!(simple.intent, "multi_part");
        assert_eq!(complex.intent, "diagnostic");
        assert!(complex.complexity > simple.complexity);
        assert!(complex.recommended_top_k > simple.recommended_top_k);
    }

    #[test]
    fn adaptive_retrieval_selects_multi_part_strategy() {
        let profile =
            AdaptiveRetrievalProfile::for_question("비교해 줘.\n- BM25\n- Vector Search", 20);
        assert_eq!(profile.intent, "multi_part");
        assert_eq!(profile.strategy, "multi_query_hybrid_rrf");
    }

    #[test]
    fn extracts_only_explicitly_ordered_prose_subgoals() {
        let question = "Trace the request path, then inspect the owning function, after that verify the database write.";
        let plan = QueryPlan::from_question(question);
        assert_eq!(plan.queries[0], question);
        assert!(plan
            .queries
            .iter()
            .any(|query| query.contains("inspect the owning function")));
        assert!(plan
            .queries
            .iter()
            .any(|query| query.contains("verify the database write")));
    }

    #[test]
    fn ordered_subgoal_offsets_remain_utf8_safe_after_expanding_lowercase_mapping() {
        let question =
            "İşlem akışını incele, then inspect the owning function, after that verify the write.";
        let plan = QueryPlan::from_question(question);
        assert!(plan
            .queries
            .iter()
            .any(|query| query.contains("inspect the owning function")));
        assert!(plan
            .queries
            .iter()
            .any(|query| query.contains("verify the write")));
    }

    #[test]
    fn multi_hop_profile_expands_candidates_and_selects_graph_routes() {
        let question = "Trace the call chain from HTTP handler through runtime, then inspect the database lease.";
        let profile = AdaptiveRetrievalProfile::for_question(question, 20);
        assert_eq!(profile.intent, "multi_hop");
        assert_eq!(profile.strategy, "ordered_subgoal_multi_query_hybrid_rrf");
        let route = RetrievalRoutePlan::for_question(question, true, true, false);
        assert!(route.recommended_channels.contains(&"graph"));
        assert!(route.recommended_channels.contains(&"symbol"));
        assert!(route.reasons.contains(&"multi_hop_dependency_path_intent"));
        assert!(route.reasons.contains(&"multi_hop_project_path_intent"));
        assert!(!route.recommended_channels.contains(&"temporal"));
    }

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
    fn limits_subqueries_to_twelve() {
        let question = "분석해 줘.\n1. A 항목\n2. B 항목\n3. C 항목\n4. D 항목\n5. E 항목\n6. F 항목\n7. G 항목\n8. H 항목\n9. I 항목\n10. J 항목\n11. K 항목\n12. L 항목";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries.len(), 13);
        assert!(plan.queries.iter().any(|query| query == "L 항목"));
        assert!(!plan.truncated);
    }

    #[test]
    fn exact_subquery_budget_is_not_reported_as_truncated() {
        let question = "분석해 줘.\n1. A 항목\n2. B 항목\n3. C 항목\n4. D 항목\n5. E 항목\n6. F 항목\n7. G 항목\n8. H 항목\n9. I 항목\n10. J 항목\n11. K 항목\n12. L 항목";
        let plan = QueryPlan::from_question(question);
        assert_eq!(plan.queries.len(), 13);
        assert!(!plan.truncated);
    }

    #[test]
    fn reports_when_explicit_subqueries_are_truncated_by_the_budget() {
        let question = "분석해 줘.\n1. A 항목\n2. B 항목\n3. C 항목\n4. D 항목\n5. E 항목\n6. F 항목\n7. G 항목\n8. H 항목\n9. I 항목\n10. J 항목\n11. K 항목\n12. L 항목\n13. M 항목";
        let plan = QueryPlan::from_question(question);
        assert!(plan.decomposed);
        assert!(plan.truncated);
        assert_eq!(plan.queries.len(), 13);
        assert!(plan.queries.iter().any(|query| query == "L 항목"));
        assert!(!plan.queries.iter().any(|query| query == "M 항목"));
    }

    #[test]
    fn ignores_non_list_lines() {
        let question = "설명해 줘.\nRust ownership\nC++ RAII";
        let plan = QueryPlan::from_question(question);

        assert_eq!(plan.queries.len(), 1);
        assert!(!plan.decomposed);
    }
}
