use crate::agent_control;
use axum::{extract::State, http::{HeaderMap, StatusCode}, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::{BTreeMap, BTreeSet}, sync::Arc};

use crate::AppState;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

#[derive(Debug, Deserialize)]
pub struct LockTraceRequest {
    /// Optional project scope for inclusion in the persistent execution ledger.
    pub project_id: Option<String>,
    /// Ordered lock events from one or more instrumented worker threads.
    pub events: Vec<LockTraceEvent>,
}

#[derive(Debug, Deserialize)]
pub struct LockTraceEvent {
    pub thread_id: String,
    pub lock_id: String,
    /// "acquire" or "release".
    pub operation: String,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LockEdge {
    before: String,
    after: String,
    thread_id: String,
    sequence: u64,
}

fn analyze(events: &[LockTraceEvent]) -> Result<Value, &'static str> {
    if events.len() > 100_000 {
        return Err("At most 100000 lock events are accepted");
    }

    let mut ordered = events.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| {
        a.thread_id
            .cmp(&b.thread_id)
            .then(a.sequence.cmp(&b.sequence))
    });

    let mut held = BTreeMap::<String, Vec<String>>::new();
    let mut last_sequence = BTreeMap::<String, u64>::new();
    let mut edges = BTreeSet::<LockEdge>::new();
    let mut locks = BTreeSet::<String>::new();

    for event in ordered {
        if event.thread_id.trim().is_empty()
            || event.thread_id.len() > 256
            || event.lock_id.trim().is_empty()
            || event.lock_id.len() > 256
        {
            return Err("thread_id and lock_id must contain 1 to 256 bytes");
        }
        if last_sequence
            .insert(event.thread_id.clone(), event.sequence)
            .is_some_and(|previous| event.sequence <= previous)
        {
            return Err("sequence must increase strictly within each thread");
        }
        locks.insert(event.lock_id.clone());
        if locks.len() > 4096 {
            return Err("At most 4096 distinct lock identities are accepted");
        }
        let stack = held.entry(event.thread_id.clone()).or_default();
        match event.operation.as_str() {
            "acquire" => {
                if stack.len() >= 256 {
                    return Err("A thread may hold at most 256 locks in one trace");
                }
                for previous in stack.iter() {
                    if previous != &event.lock_id {
                        edges.insert(LockEdge {
                            before: previous.clone(),
                            after: event.lock_id.clone(),
                            thread_id: event.thread_id.clone(),
                            sequence: event.sequence,
                        });
                        if edges.len() > 250_000 {
                            return Err("Lock-order trace produces too many edges; reduce held-lock depth");
                        }
                    }
                }
                stack.push(event.lock_id.clone());
            }
            "release" => {
                let Some(position) = stack.iter().rposition(|lock| lock == &event.lock_id) else {
                    return Err("release event has no matching held lock");
                };
                stack.remove(position);
            }
            _ => return Err("operation must be acquire or release"),
        }
    }

    let mut adjacency = BTreeMap::<String, BTreeSet<String>>::new();
    for lock in &locks {
        adjacency.entry(lock.clone()).or_default();
    }
    for edge in &edges {
        adjacency
            .entry(edge.before.clone())
            .or_default()
            .insert(edge.after.clone());
    }

    let mut color = BTreeMap::<String, u8>::new();
    let mut path = Vec::<String>::new();
    let mut cycles = Vec::<Vec<String>>::new();
    for start_node in &locks {
        if color.get(start_node).copied().unwrap_or(0) != 0 {
            continue;
        }
        color.insert(start_node.clone(), 1);
        path.push(start_node.clone());
        let first_neighbors = adjacency
            .get(start_node)
            .map(|neighbors| neighbors.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let mut frames = vec![(start_node.clone(), first_neighbors, 0usize)];

        while let Some((node, neighbors, next_index)) = frames.last_mut() {
            if *next_index >= neighbors.len() {
                let finished = node.clone();
                color.insert(finished.clone(), 2);
                frames.pop();
                if path.last() == Some(&finished) {
                    path.pop();
                }
                continue;
            }

            let next = neighbors[*next_index].clone();
            *next_index += 1;
            match color.get(&next).copied().unwrap_or(0) {
                0 => {
                    color.insert(next.clone(), 1);
                    path.push(next.clone());
                    let next_neighbors = adjacency
                        .get(&next)
                        .map(|items| items.iter().cloned().collect::<Vec<_>>())
                        .unwrap_or_default();
                    frames.push((next, next_neighbors, 0));
                }
                1 => {
                    if let Some(cycle_start) = path.iter().position(|item| item == &next) {
                        let mut cycle = path[cycle_start..].to_vec();
                        cycle.push(next);
                        if !cycles.contains(&cycle) && cycles.len() < 128 {
                            cycles.push(cycle);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let edge_values = edges
        .iter()
        .map(|edge| json!({
            "before": edge.before,
            "after": edge.after,
            "thread_id": edge.thread_id,
            "sequence": edge.sequence
        }))
        .collect::<Vec<_>>();

    Ok(json!({
        "status": "analyzed",
        "lock_count": locks.len(),
        "observed_order_count": edges.len(),
        "cycle_count": cycles.len(),
        "potential_deadlock_cycles": cycles,
        "observed_orders": edge_values,
        "scope": "trace_derived_lock_order_graph",
        "limitations": [
            "This endpoint analyzes supplied instrumentation traces; it does not intercept OS or Tokio mutex operations automatically.",
            "A cycle is a potential lock-order deadlock, not proof that two threads deadlocked in the same execution.",
            "Trace completeness, lock identity stability, and correct acquire/release instrumentation are caller responsibilities."
        ]
    }))
}

pub async fn analyze_lock_trace(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<LockTraceRequest>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let result = analyze(&request.events)
        .map_err(|message| (StatusCode::BAD_REQUEST, Json(json!({"error": message}))))?;
    if let Some(project_id) = request.project_id.as_deref() {
        if project_id.trim().is_empty() || project_id.len() > 128 {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"project_id must contain 1 to 128 bytes"})),
            ));
        }
        agent_control::require_permission(&state, project_id, "workspace.read", "project").await?;
        agent_control::record_event(
            &state,
            project_id,
            "runtime.lock_order.analyzed",
            None,
            json!({
                "status": result.get("status"),
                "lock_count": result.get("lock_count"),
                "observed_order_count": result.get("observed_order_count"),
                "cycle_count": result.get("cycle_count"),
                "potential_deadlock_cycles": result.get("potential_deadlock_cycles"),
                "trace_event_count": request.events.len(),
                "scope": result.get("scope")
            }),
        )
        .await?;
    }
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(thread: &str, lock: &str, operation: &str, sequence: u64) -> LockTraceEvent {
        LockTraceEvent {
            thread_id: thread.into(),
            lock_id: lock.into(),
            operation: operation.into(),
            sequence,
        }
    }

    #[test]
    fn detects_opposite_lock_acquisition_orders() {
        let events = vec![
            event("t1", "A", "acquire", 1),
            event("t1", "B", "acquire", 2),
            event("t1", "B", "release", 3),
            event("t1", "A", "release", 4),
            event("t2", "B", "acquire", 1),
            event("t2", "A", "acquire", 2),
        ];
        let report = analyze(&events).unwrap();
        assert_eq!(report["cycle_count"], 1);
        assert_eq!(report["potential_deadlock_cycles"][0], json!(["A", "B", "A"]));
    }

    #[test]
    fn does_not_report_a_cycle_for_consistent_lock_order() {
        let events = vec![
            event("t1", "A", "acquire", 1),
            event("t1", "B", "acquire", 2),
            event("t2", "A", "acquire", 1),
            event("t2", "B", "acquire", 2),
        ];
        let report = analyze(&events).unwrap();
        assert_eq!(report["cycle_count"], 0);
    }

    #[test]
    fn rejects_non_monotonic_sequences_and_excessive_held_lock_depth() {
        assert!(analyze(&[
            event("t1", "A", "acquire", 4),
            event("t1", "B", "acquire", 4),
        ]).is_err());

        let mut too_deep = Vec::new();
        for index in 0..257 {
            too_deep.push(event("t1", &format!("L{index}"), "acquire", index + 1));
        }
        assert!(analyze(&too_deep).is_err());
    }

    #[test]
    fn rejects_unmatched_release_and_unknown_operations() {
        assert!(analyze(&[event("t1", "A", "release", 1)]).is_err());
        assert!(analyze(&[event("t1", "A", "lock", 1)]).is_err());
    }
}
