use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use crate::agent_control;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ImpactQuery {
    pub symbol: String,
    pub limit: Option<usize>,
}

fn symbol_matches(candidate: &str, query: &str) -> bool {
    candidate == query
        || candidate.rsplit("::").next() == Some(query)
        || candidate.rsplit('.').next() == Some(query)
}

fn dependency_matches(target: &str, query: &str) -> bool {
    target == query
        || target.ends_with(&format!("::{query}"))
        || target.ends_with(&format!(".{query}"))
}

fn resolve_dependency_file(
    kind: &str,
    target: &str,
    all_paths: &BTreeSet<String>,
) -> Option<String> {
    let normalized = target
        .trim()
        .trim_matches(|character: char| matches!(character, '<' | '>' | '"'))
        .replace('\\', "/");
    let normalized = normalized
        .trim_start_matches("./")
        .trim_start_matches("../")
        .to_string();
    let direct: BTreeSet<String> = all_paths
        .iter()
        .filter(|candidate| {
            candidate.as_str() == normalized.as_str()
                || candidate.ends_with(&format!("/{normalized}"))
                || (kind == "mod"
                    && (candidate.ends_with(&format!("/{normalized}.rs"))
                        || candidate.ends_with(&format!("/{normalized}/mod.rs"))))
        })
        .cloned()
        .collect();
    if direct.len() == 1 {
        return direct.into_iter().next();
    }
    if !direct.is_empty() {
        return None;
    }

    if kind == "import" && (target.trim().starts_with("./") || target.trim().starts_with("../")) {
        let mut candidates = BTreeSet::<String>::new();
        for extension in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"] {
            for candidate in all_paths.iter().filter(|candidate| {
                candidate.ends_with(&format!("/{normalized}.{extension}"))
                    || candidate.ends_with(&format!("/{normalized}/index.{extension}"))
            }) {
                candidates.insert(candidate.clone());
            }
        }
        if candidates.len() == 1 {
            return candidates.into_iter().next();
        }
        if candidates.len() > 1 {
            return None;
        }
    }

    if matches!(kind, "use" | "glob_use") {
        let local = normalized
            .strip_prefix("crate::")
            .or_else(|| normalized.strip_prefix("self::"))
            .or_else(|| normalized.strip_prefix("super::"));
        let local = local?;
        let local = local.trim_end_matches("::*");
        let segments: Vec<&str> = local
            .split("::")
            .filter(|segment| !segment.is_empty())
            .collect();
        for count in (1..=segments.len()).rev() {
            let module = segments[..count].join("/");
            let candidates: BTreeSet<String> = all_paths
                .iter()
                .filter(|candidate| {
                    candidate.ends_with(&format!("/{module}.rs"))
                        || candidate.ends_with(&format!("/{module}/mod.rs"))
                })
                .cloned()
                .collect();
            if candidates.len() == 1 {
                return candidates.into_iter().next();
            }
            if candidates.len() > 1 {
                return None;
            }
        }
    }
    None
}

fn transitive_file_dependents(
    seeds: &BTreeSet<String>,
    reverse_dependencies: &BTreeMap<String, BTreeSet<String>>,
    definition_paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut visited = seeds.clone();
    let mut queue = VecDeque::from_iter(seeds.iter().cloned());
    let mut dependents = BTreeSet::new();
    while let Some(dependency) = queue.pop_front() {
        if let Some(parents) = reverse_dependencies.get(&dependency) {
            for parent in parents {
                if visited.insert(parent.clone()) {
                    if !seeds.contains(parent) && !definition_paths.contains(parent) {
                        dependents.insert(parent.clone());
                    }
                    queue.push_back(parent.clone());
                }
            }
        }
    }
    dependents
}

fn impact_risk_tier(incoming_references: usize, impacted_files: usize) -> &'static str {
    if impacted_files >= 20 || incoming_references >= 50 {
        "critical"
    } else if impacted_files >= 8 || incoming_references >= 20 {
        "high"
    } else if impacted_files >= 3 || incoming_references >= 5 {
        "medium"
    } else {
        "low"
    }
}

/// Returns bounded dependency cycles using a color-marked DFS.
/// Nodes are file paths and edges are statically resolved workspace file dependencies.
fn find_dependency_cycles(
    adjacency: &BTreeMap<String, BTreeSet<String>>,
    limit: usize,
) -> Vec<Vec<String>> {
    let mut colors = BTreeMap::<String, u8>::new();
    let mut cycles = Vec::new();

    // Explicit frames avoid consuming the async/runtime thread stack on large graphs.
    for start in adjacency.keys() {
        if colors.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }
        colors.insert(start.clone(), 1);
        let initial_neighbors = adjacency
            .get(start)
            .map(|items| items.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let mut stack = vec![(start.clone(), initial_neighbors, 0usize)];

        while let Some((node, neighbors, next_index)) = stack.last_mut() {
            if *next_index >= neighbors.len() {
                colors.insert(node.clone(), 2);
                stack.pop();
                continue;
            }

            let next = neighbors[*next_index].clone();
            *next_index += 1;
            match colors.get(&next).copied().unwrap_or(0) {
                0 => {
                    colors.insert(next.clone(), 1);
                    let next_neighbors = adjacency
                        .get(&next)
                        .map(|items| items.iter().cloned().collect::<Vec<_>>())
                        .unwrap_or_default();
                    stack.push((next, next_neighbors, 0));
                }
                1 => {
                    if let Some(position) = stack.iter().position(|(item, _, _)| item == &next) {
                        let mut cycle = stack[position..]
                            .iter()
                            .map(|(item, _, _)| item.clone())
                            .collect::<Vec<_>>();
                        cycle.push(next);
                        cycles.push(cycle);
                        if cycles.len() >= limit {
                            return cycles;
                        }
                    }
                }
                _ => {}
            }
        }
        if cycles.len() >= limit {
            break;
        }
    }
    cycles
}

pub async fn analyze_dependencies(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let scan_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id = ? ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1"
    ).bind(&project_id).fetch_optional(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load latest scan","details":e.to_string()}))))?;
    let scan_id = scan_id.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Project has no workspace scan"})),
        )
    })?;
    let rows = sqlx::query(
        "SELECT path, analysis_json FROM workspace_semantic_files WHERE scan_id = ? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load semantic records","details":e.to_string()}))))?;
    let paths: BTreeSet<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("path"))
        .collect();
    let mut by_kind = std::collections::BTreeMap::<String, usize>::new();
    let mut file_edges = Vec::<Value>::new();
    let mut unresolved = Vec::<Value>::new();
    let mut adjacency = BTreeMap::<String, BTreeSet<String>>::new();
    let mut symbol_edges = 0usize;
    let mut malformed = 0usize;
    for row in &rows {
        let source: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let Ok(analysis) = serde_json::from_str::<Value>(&raw) else {
            malformed += 1;
            continue;
        };
        let Some(dependencies) = analysis.get("dependencies").and_then(Value::as_array) else {
            continue;
        };
        for dep in dependencies {
            let kind = dep
                .get("dependency_kind")
                .and_then(Value::as_str)
                .unwrap_or("dependency");
            if kind == "system_include" {
                continue;
            }
            *by_kind.entry(kind.to_string()).or_default() += 1;
            let target = dep
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if matches!(kind, "include" | "import" | "mod") {
                let normalized = target.replace('\\', "/");
                let matched = paths.iter().find(|candidate| {
                    candidate.as_str() == normalized
                        || candidate.ends_with(&format!("/{normalized}"))
                        || (kind == "mod" && candidate.ends_with(&format!("/{normalized}.rs")))
                });
                if let Some(destination) = matched {
                    file_edges.push(json!({"source":source,"target":destination,"kind":kind}));
                    adjacency
                        .entry(source.clone())
                        .or_default()
                        .insert(destination.clone());
                    adjacency.entry(destination.clone()).or_default();
                } else {
                    unresolved.push(json!({"source":source,"target":target,"kind":kind}));
                }
            } else {
                symbol_edges += 1;
            }
        }
    }
    let cycles = find_dependency_cycles(&adjacency, 100);
    let connected: BTreeSet<String> = adjacency
        .iter()
        .filter(|(_, targets)| !targets.is_empty())
        .flat_map(|(source, targets)| {
            std::iter::once((*source).clone()).chain(targets.iter().cloned())
        })
        .collect();
    let orphan_files: Vec<String> = paths.difference(&connected).cloned().collect();
    Ok(Json(json!({
        "project_id":project_id,"scan_id":scan_id,
        "summary":{"semantic_files":rows.len(),"file_edges":file_edges.len(),"symbol_references":symbol_edges,
            "unresolved_file_dependencies":unresolved.len(),"malformed_records":malformed,
            "dependency_cycles":cycles.len(),"orphan_files":orphan_files.len()},
        "dependency_kinds":by_kind,"file_edges":file_edges,"unresolved_file_dependencies":unresolved,
        "dependency_cycles":cycles,"orphan_files":orphan_files,
        "cycle_detection":{"algorithm":"depth_first_search","cycle_limit":100,"truncated":cycles.len()>=100},
        "limitations":["File matching is a conservative path-suffix heuristic and may not honor compiler search paths or package aliases.",
            "Symbol references are counted but not compiler-resolved by this report.",
            "Orphan means a semantic file with no resolved incoming or outgoing file edge; it does not imply dead code.",
            "Cycles and orphan results only include dependencies resolved by the current static extractor."]
    })))
}

pub async fn analyze_impact(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<ImpactQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let symbol = query.symbol.trim();
    if symbol.is_empty() || symbol.len() > 256 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"symbol must contain 1 to 256 bytes"})),
        ));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let scan_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id = ? ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1"
    ).bind(&project_id).fetch_optional(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load latest scan","details":e.to_string()}))))?;
    let scan_id = scan_id.ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Project has no workspace scan"})),
        )
    })?;
    let rows = sqlx::query(
        "SELECT path, language, analysis_json FROM workspace_semantic_files WHERE scan_id = ? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load semantic records","details":e.to_string()}))))?;

    let mut definitions = Vec::<Value>::new();
    let mut definition_paths = BTreeSet::<String>::new();
    let mut parsed = 0usize;
    let mut malformed = 0usize;
    for row in &rows {
        let path: String = row.get("path");
        let language: String = row.get("language");
        let raw: String = row.get("analysis_json");
        let analysis: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => {
                malformed += 1;
                continue;
            }
        };
        parsed += 1;
        if let Some(symbols) = analysis.get("symbols").and_then(Value::as_array) {
            for item in symbols {
                let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                let qualified = item
                    .get("qualified_name")
                    .and_then(Value::as_str)
                    .unwrap_or(name);
                if symbol_matches(name, symbol) || symbol_matches(qualified, symbol) {
                    definition_paths.insert(path.clone());
                    definitions.push(json!({"path":path,"language":language,"name":name,"qualified_name":qualified,
                        "kind":item.get("kind").cloned().unwrap_or(Value::Null),
                        "public":item.get("public").and_then(Value::as_bool).unwrap_or(false)}));
                }
            }
        }
    }
    if definitions.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(
                json!({"error":"Symbol was not found in latest semantic index",
            "project_id":project_id,"scan_id":scan_id,"symbol":symbol,"parsed_files":parsed,"malformed_files":malformed}),
            ),
        ));
    }

    let mut direct_impacted = BTreeSet::<String>::new();
    let mut incoming = 0usize;
    let mut unresolved = 0usize;
    let all_paths: BTreeSet<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("path"))
        .collect();
    let mut reverse_dependencies = BTreeMap::<String, BTreeSet<String>>::new();
    for row in &rows {
        let path: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let Ok(analysis) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if let Some(dependencies) = analysis.get("dependencies").and_then(Value::as_array) {
            for dependency in dependencies {
                let target = dependency
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if dependency_matches(target, symbol) {
                    incoming += 1;
                    if !definition_paths.contains(&path) {
                        direct_impacted.insert(path.clone());
                    }
                    if dependency
                        .get("source_module")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .is_empty()
                    {
                        unresolved += 1;
                    }
                }
                let kind = dependency
                    .get("dependency_kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if matches!(kind, "include" | "import" | "mod" | "use" | "glob_use") {
                    if let Some(destination) = resolve_dependency_file(kind, target, &all_paths) {
                        reverse_dependencies
                            .entry(destination)
                            .or_default()
                            .insert(path.clone());
                    }
                }
            }
        }
    }
    let seeds: BTreeSet<String> = definition_paths.union(&direct_impacted).cloned().collect();
    let transitive_only =
        transitive_file_dependents(&seeds, &reverse_dependencies, &definition_paths);
    let mut impacted = direct_impacted.clone();
    impacted.extend(transitive_only.iter().cloned());
    let files: Vec<Value> = impacted
        .iter()
        .take(limit)
        .map(|path| json!({"path":path}))
        .collect();
    let risk_tier = impact_risk_tier(incoming, impacted.len());
    let ambiguous = definitions.len() != 1;
    Ok(Json(json!({
        "project_id":project_id,"scan_id":scan_id,"query":symbol,
        "resolution":{"status":if ambiguous {"ambiguous"} else {"unique"},"definition_count":definitions.len(),"definitions":definitions},
        "impact":{"incoming_references":incoming,"direct_impacted_file_count":direct_impacted.len(),
            "transitive_dependency_file_count":transitive_only.len(),"impacted_file_count":impacted.len(),
            "returned_file_count":files.len(),"files":files,"unresolved_source_modules":unresolved,
            "assessment":{"risk_tier":risk_tier,"requires_manual_review":ambiguous || unresolved>0 || matches!(risk_tier,"high"|"critical"),
                "basis":"direct symbol references plus bounded transitive reverse file dependencies; heuristic path resolution, not compiler-grade blast-radius proof"}},
        "index":{"semantic_files":rows.len(),"parsed_files":parsed,"malformed_files":malformed,"truncated":impacted.len()>limit},
        "limitations":["Static dependency extraction only; this is not compiler-grade name resolution.",
            "Dynamic dispatch, macro expansion, conditional compilation, and runtime-generated references may be absent.",
            "Short-name matches can be ambiguous; inspect all definitions before changing code."]
    })))
}

/// Computes a bounded reverse-dependency blast radius for a proposed Patch Batch.
/// Missing scans and incomplete static extraction are reported as uncertainty,
/// never interpreted as an empty impact set.
pub(crate) async fn analyze_patch_batch_impact(
    pool: &sqlx::SqlitePool,
    project_id: &str,
    changed_paths: &[String],
) -> Result<Value, String> {
    if changed_paths.is_empty() || changed_paths.len() > 20 {
        return Err("Patch impact requires 1-20 changed paths".into());
    }
    let scan_id:Option<String>=sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id=? ORDER BY scanned_at_unix DESC,rowid DESC LIMIT 1"
    ).bind(project_id).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let Some(scan_id) = scan_id else {
        return Ok(
            json!({"status":"unavailable","reason":"No workspace semantic scan exists","requires_manual_review":true}),
        );
    };
    let indexed_file_count:i64=sqlx::query_scalar(
        "SELECT COUNT(*) FROM workspace_semantic_files WHERE scan_id=? AND analysis_json IS NOT NULL"
    ).bind(&scan_id).fetch_one(pool).await.map_err(|e|e.to_string())?;
    let rows=sqlx::query(
        "SELECT path,analysis_json FROM workspace_semantic_files WHERE scan_id=? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    let scan_truncated = indexed_file_count > rows.len() as i64;
    let all_paths: BTreeSet<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("path"))
        .collect();
    let seeds: BTreeSet<String> = changed_paths
        .iter()
        .filter(|path| all_paths.contains(*path))
        .cloned()
        .collect();
    let missing: Vec<String> = changed_paths
        .iter()
        .filter(|path| !all_paths.contains(*path))
        .cloned()
        .collect();
    let mut reverse = BTreeMap::<String, BTreeSet<String>>::new();
    let mut malformed = 0usize;
    let mut missing_dependency_metadata = 0usize;
    let mut unresolved = 0usize;
    for row in &rows {
        let source: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let Ok(analysis) = serde_json::from_str::<Value>(&raw) else {
            malformed += 1;
            continue;
        };
        let Some(dependencies) = analysis.get("dependencies").and_then(Value::as_array) else {
            missing_dependency_metadata += 1;
            continue;
        };
        for dependency in dependencies {
            let kind = dependency
                .get("dependency_kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(kind, "include" | "import" | "mod" | "use" | "glob_use") {
                continue;
            }
            let target = dependency
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(destination) = resolve_dependency_file(kind, target, &all_paths) {
                reverse
                    .entry(destination)
                    .or_default()
                    .insert(source.clone());
            } else {
                unresolved += 1;
            }
        }
    }
    let mut direct = BTreeSet::new();
    let mut incoming_references = 0usize;
    for seed in &seeds {
        if let Some(parents) = reverse.get(seed) {
            incoming_references = incoming_references.saturating_add(parents.len());
            direct.extend(
                parents
                    .iter()
                    .filter(|path| !seeds.contains(*path))
                    .cloned(),
            );
        }
    }
    let all_dependents = transitive_file_dependents(&seeds, &reverse, &seeds);
    let transitive: BTreeSet<String> = all_dependents.difference(&direct).cloned().collect();
    let mut impacted = direct.clone();
    impacted.extend(transitive.iter().cloned());
    let is_test_path = |path: &str| {
        let lower = path.to_ascii_lowercase();
        lower
            .split('/')
            .any(|part| matches!(part, "tests" | "test" | "__tests__"))
            || lower
                .rsplit('/')
                .next()
                .is_some_and(|name| name.contains("test") || name.contains("spec"))
    };
    let selected_tests: Vec<String> = impacted
        .iter()
        .filter(|path| is_test_path(path))
        .take(100)
        .cloned()
        .collect();
    let risk = impact_risk_tier(incoming_references, impacted.len());
    let partial = malformed > 0
        || missing_dependency_metadata > 0
        || unresolved > 0
        || !missing.is_empty()
        || scan_truncated;
    let files: Vec<String> = impacted.iter().take(500).cloned().collect();
    Ok(json!({
        "status":if partial {"partial"} else {"complete"},
        "scan_id":scan_id,
        "changed_paths":changed_paths,
        "indexed_changed_paths":seeds,
        "unindexed_changed_paths":missing,
        "direct_dependent_count":direct.len(),
        "transitive_dependent_count":transitive.len(),
        "impacted_file_count":impacted.len(),
        "impacted_files":files,
        "selected_test_files":selected_tests,
        "test_selection_status":if partial {"incomplete_static_candidates"} else {"static_dependency_candidates"},
        "test_selection_is_heuristic":true,
        "incoming_dependency_references":incoming_references,
        "unresolved_dependency_count":unresolved,
        "missing_dependency_metadata_count":missing_dependency_metadata,
        "malformed_semantic_records":malformed,
        "indexed_file_count":indexed_file_count,
        "analyzed_file_count":rows.len(),
        "scan_truncated":scan_truncated,
        "risk_tier":risk,
        "requires_manual_review":partial || matches!(risk,"high"|"critical"),
        "truncated":impacted.len()>500,
        "basis":"reverse static file dependencies from the latest semantic scan; not compiler-grade proof"
    }))
}
pub(crate) async fn analyze_patch_batch_impact_postgres(
    pool: &sqlx::PgPool,
    project_id: &str,
    changed_paths: &[String],
) -> Result<Value, String> {
    if changed_paths.is_empty() || changed_paths.len() > 20 {
        return Err("Patch impact requires 1-20 changed paths".into());
    }
    let scan_id:Option<String>=sqlx::query_scalar(
        "SELECT id FROM agent.workspace_scan_runs WHERE project_id=$1 ORDER BY scanned_at_unix DESC,id DESC LIMIT 1"
    ).bind(project_id).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let Some(scan_id) = scan_id else {
        return Ok(
            json!({"status":"unavailable","reason":"No workspace semantic scan exists","requires_manual_review":true}),
        );
    };
    let indexed_file_count:i64=sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM agent.workspace_semantic_files WHERE scan_id=$1 AND analysis_json IS NOT NULL"
    ).bind(&scan_id).fetch_one(pool).await.map_err(|e|e.to_string())?;
    let rows=sqlx::query(
        "SELECT path,analysis_json FROM agent.workspace_semantic_files WHERE scan_id=$1 AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    let scan_truncated = indexed_file_count > rows.len() as i64;
    let all_paths: BTreeSet<String> = rows
        .iter()
        .map(|row| row.get::<String, _>("path"))
        .collect();
    let seeds: BTreeSet<String> = changed_paths
        .iter()
        .filter(|path| all_paths.contains(*path))
        .cloned()
        .collect();
    let missing: Vec<String> = changed_paths
        .iter()
        .filter(|path| !all_paths.contains(*path))
        .cloned()
        .collect();
    let mut reverse = BTreeMap::<String, BTreeSet<String>>::new();
    let mut malformed = 0usize;
    let mut missing_dependency_metadata = 0usize;
    let mut unresolved = 0usize;
    for row in &rows {
        let source: String = row.get("path");
        let analysis: Value = row.get("analysis_json");
        if !analysis.is_object() {
            malformed += 1;
            continue;
        }
        let Some(dependencies) = analysis.get("dependencies").and_then(Value::as_array) else {
            missing_dependency_metadata += 1;
            continue;
        };
        for dependency in dependencies {
            let kind = dependency
                .get("dependency_kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !matches!(kind, "include" | "import" | "mod" | "use" | "glob_use") {
                continue;
            }
            let target = dependency
                .get("target")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(destination) = resolve_dependency_file(kind, target, &all_paths) {
                reverse
                    .entry(destination)
                    .or_default()
                    .insert(source.clone());
            } else {
                unresolved += 1;
            }
        }
    }
    let mut direct = BTreeSet::new();
    let mut incoming_references = 0usize;
    for seed in &seeds {
        if let Some(parents) = reverse.get(seed) {
            incoming_references = incoming_references.saturating_add(parents.len());
            direct.extend(
                parents
                    .iter()
                    .filter(|path| !seeds.contains(*path))
                    .cloned(),
            );
        }
    }
    let all_dependents = transitive_file_dependents(&seeds, &reverse, &seeds);
    let transitive: BTreeSet<String> = all_dependents.difference(&direct).cloned().collect();
    let mut impacted = direct.clone();
    impacted.extend(transitive.iter().cloned());
    let is_test_path = |path: &str| {
        let lower = path.to_ascii_lowercase();
        lower
            .split('/')
            .any(|part| matches!(part, "tests" | "test" | "__tests__"))
            || lower
                .rsplit('/')
                .next()
                .is_some_and(|name| name.contains("test") || name.contains("spec"))
    };
    let selected_tests: Vec<String> = impacted
        .iter()
        .filter(|path| is_test_path(path))
        .take(100)
        .cloned()
        .collect();
    let risk = impact_risk_tier(incoming_references, impacted.len());
    let partial = malformed > 0
        || missing_dependency_metadata > 0
        || unresolved > 0
        || !missing.is_empty()
        || scan_truncated;
    let files: Vec<String> = impacted.iter().take(500).cloned().collect();
    Ok(json!({
        "status":if partial {"partial"} else {"complete"},
        "scan_id":scan_id,
        "changed_paths":changed_paths,
        "indexed_changed_paths":seeds,
        "unindexed_changed_paths":missing,
        "direct_dependent_count":direct.len(),
        "transitive_dependent_count":transitive.len(),
        "impacted_file_count":impacted.len(),
        "impacted_files":files,
        "selected_test_files":selected_tests,
        "test_selection_status":if partial {"incomplete_static_candidates"} else {"static_dependency_candidates"},
        "test_selection_is_heuristic":true,
        "incoming_dependency_references":incoming_references,
        "unresolved_dependency_count":unresolved,
        "missing_dependency_metadata_count":missing_dependency_metadata,
        "malformed_semantic_records":malformed,
        "indexed_file_count":indexed_file_count,
        "analyzed_file_count":rows.len(),
        "scan_truncated":scan_truncated,
        "risk_tier":risk,
        "requires_manual_review":partial || matches!(risk,"high"|"critical"),
        "truncated":impacted.len()>500,
        "basis":"reverse static file dependencies from the latest semantic scan; not compiler-grade proof"
    }))
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_file_resolution_handles_cpp_import_and_rust_module_paths() {
        let paths = BTreeSet::from([
            "src/lib.rs".to_string(),
            "src/engine.rs".to_string(),
            "src/engine/audio.rs".to_string(),
            "include/engine/audio.hpp".to_string(),
            "src/app.ts".to_string(),
            "src/components/button.ts".to_string(),
        ]);
        assert_eq!(
            resolve_dependency_file("use", "crate::engine::audio::Mixer", &paths).as_deref(),
            Some("src/engine/audio.rs")
        );
        assert_eq!(
            resolve_dependency_file("mod", "engine", &paths).as_deref(),
            Some("src/engine.rs")
        );
        assert_eq!(
            resolve_dependency_file("include", "engine/audio.hpp", &paths).as_deref(),
            Some("include/engine/audio.hpp")
        );
        assert_eq!(
            resolve_dependency_file("import", "./components/button.ts", &paths).as_deref(),
            Some("src/components/button.ts")
        );
        assert_eq!(
            resolve_dependency_file("import", "./components/button", &paths).as_deref(),
            Some("src/components/button.ts")
        );
        assert_eq!(
            resolve_dependency_file("use", "std::sync::Arc", &paths),
            None
        );
    }

    #[test]
    fn transitive_impact_follows_reverse_file_dependencies_without_cycles() {
        let seeds = BTreeSet::from(["definition.rs".to_string(), "direct.rs".to_string()]);
        let reverse = BTreeMap::from([
            (
                "definition.rs".to_string(),
                BTreeSet::from(["direct.rs".to_string()]),
            ),
            (
                "direct.rs".to_string(),
                BTreeSet::from(["consumer.rs".to_string()]),
            ),
            (
                "consumer.rs".to_string(),
                BTreeSet::from(["app.rs".to_string()]),
            ),
            (
                "app.rs".to_string(),
                BTreeSet::from(["consumer.rs".to_string()]),
            ),
        ]);
        let definitions = BTreeSet::from(["definition.rs".to_string()]);
        let impacted = transitive_file_dependents(&seeds, &reverse, &definitions);
        assert_eq!(
            impacted,
            BTreeSet::from(["app.rs".to_string(), "consumer.rs".to_string()])
        );
    }

    #[test]
    fn impact_risk_tier_uses_bounded_fanout_thresholds() {
        assert_eq!(impact_risk_tier(0, 0), "low");
        assert_eq!(impact_risk_tier(5, 2), "medium");
        assert_eq!(impact_risk_tier(20, 1), "high");
        assert_eq!(impact_risk_tier(2, 20), "critical");
    }

    #[test]
    fn matches_qualified_and_short_names() {
        assert!(symbol_matches("crate::audio::Mixer", "Mixer"));
        assert!(symbol_matches("Mixer", "Mixer"));
        assert!(!symbol_matches("MixerFactory", "Mixer"));
    }

    #[test]
    fn dependency_matching_avoids_prefix_collisions() {
        assert!(dependency_matches("crate::audio::Mixer", "Mixer"));
        assert!(!dependency_matches("MixerFactory", "Mixer"));
    }

    #[test]
    fn detects_direct_and_indirect_dependency_cycles() {
        let graph = BTreeMap::from([
            ("a.rs".to_string(), BTreeSet::from(["b.rs".to_string()])),
            ("b.rs".to_string(), BTreeSet::from(["c.rs".to_string()])),
            ("c.rs".to_string(), BTreeSet::from(["a.rs".to_string()])),
            ("isolated.rs".to_string(), BTreeSet::new()),
        ]);
        let cycles = find_dependency_cycles(&graph, 10);
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].first(), cycles[0].last());
        assert_eq!(cycles[0].len(), 4);
    }

    #[test]
    fn acyclic_graph_has_no_dependency_cycles() {
        let graph = BTreeMap::from([
            ("a.rs".to_string(), BTreeSet::from(["b.rs".to_string()])),
            ("b.rs".to_string(), BTreeSet::new()),
        ]);
        assert!(find_dependency_cycles(&graph, 10).is_empty());
    }

    #[test]
    fn handles_deep_dependency_chains_without_recursive_stack_growth() {
        let mut graph = BTreeMap::new();
        for index in 0..4000 {
            graph.insert(
                format!("file-{index}"),
                if index < 3999 {
                    BTreeSet::from([format!("file-{}", index + 1)])
                } else {
                    BTreeSet::new()
                },
            );
        }
        assert!(find_dependency_cycles(&graph, 10).is_empty());
    }

    #[test]
    fn cycle_reporting_respects_result_limit() {
        let graph = BTreeMap::from([
            ("a".to_string(), BTreeSet::from(["a".to_string()])),
            ("b".to_string(), BTreeSet::from(["b".to_string()])),
        ]);
        assert_eq!(find_dependency_cycles(&graph, 1).len(), 1);
    }
}
