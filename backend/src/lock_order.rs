use crate::agent_control;
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::Response,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ops::{Deref, DerefMut},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use tokio::sync::{Mutex as TokioMutex, MutexGuard};

use crate::AppState;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;
tokio::task_local! {
    static HELD_LOCKS: RefCell<Vec<&'static str>>;
}

const MAX_OBSERVED_LOCK_ORDERS: usize = 10_000;

static OBSERVED_LOCK_ORDERS: OnceLock<Mutex<BTreeSet<(String, String)>>> = OnceLock::new();
static DROPPED_LOCK_ORDER_EDGES: AtomicU64 = AtomicU64::new(0);

fn observed_lock_orders() -> &'static Mutex<BTreeSet<(String, String)>> {
    OBSERVED_LOCK_ORDERS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

/// Establishes a logical lock-acquisition scope for each HTTP request. Tokio
/// task-local state follows the future across worker-thread migration.
pub async fn track_request(request: Request, next: Next) -> Response {
    HELD_LOCKS
        .scope(RefCell::new(Vec::new()), next.run(request))
        .await
}

fn insert_observed_edge(
    observed: &mut BTreeSet<(String, String)>,
    before: &str,
    after: &str,
) -> bool {
    let edge = (before.to_string(), after.to_string());
    if observed.contains(&edge) {
        return true;
    }
    if observed.len() >= MAX_OBSERVED_LOCK_ORDERS {
        return false;
    }
    observed.insert(edge)
}

fn record_lock_order_edge(lock_id: &'static str) {
    let _ = HELD_LOCKS.try_with(|held| {
        let held = held.borrow();
        if let Ok(mut observed) = observed_lock_orders().lock() {
            for previous in held.iter().copied() {
                // A repeated acquisition of the same non-reentrant Tokio mutex
                // can wait forever. Preserve self-edges so the cycle detector
                // reports this self-deadlock candidate instead of dropping it.
                if !insert_observed_edge(&mut observed, previous, lock_id) {
                    DROPPED_LOCK_ORDER_EDGES.fetch_add(1, Ordering::Relaxed);
                    break;
                }
            }
        }
    });
}

fn record_lock_wait(lock_id: &'static str) {
    // Record the requested order before awaiting the mutex. If this task is
    // blocked forever, its lock-order edge must still be visible to the
    // potential-deadlock detector.
    record_lock_order_edge(lock_id);
}

fn record_lock_acquire(lock_id: &'static str) {
    // The requested order was recorded before awaiting the mutex. Recording
    // it again here would double-count dropped edges when telemetry is full.
    let _ = HELD_LOCKS.try_with(|held| held.borrow_mut().push(lock_id));
}

fn record_lock_release(lock_id: &'static str) {
    let _ = HELD_LOCKS.try_with(|held| {
        let mut held = held.borrow_mut();
        if let Some(position) = held.iter().rposition(|held_id| *held_id == lock_id) {
            held.remove(position);
        }
    });
}

/// Async mutex wrapper that records successful nested acquisitions.
pub struct TrackedMutex<T> {
    lock_id: &'static str,
    inner: TokioMutex<T>,
}

impl<T> TrackedMutex<T> {
    pub fn new(lock_id: &'static str, value: T) -> Self {
        Self {
            lock_id,
            inner: TokioMutex::new(value),
        }
    }

    pub async fn lock(&self) -> TrackedMutexGuard<'_, T> {
        record_lock_wait(self.lock_id);
        let guard = self.inner.lock().await;
        record_lock_acquire(self.lock_id);
        TrackedMutexGuard {
            lock_id: self.lock_id,
            guard,
        }
    }
}

pub struct TrackedMutexGuard<'a, T> {
    lock_id: &'static str,
    guard: MutexGuard<'a, T>,
}

impl<T> Deref for TrackedMutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl<T> DerefMut for TrackedMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl<T> Drop for TrackedMutexGuard<'_, T> {
    fn drop(&mut self) {
        record_lock_release(self.lock_id);
    }
}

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
                    // Keep self-edges: reacquiring a non-reentrant lock already
                    // held by this thread is a potential self-deadlock.
                    edges.insert(LockEdge {
                        before: previous.clone(),
                        after: event.lock_id.clone(),
                        thread_id: event.thread_id.clone(),
                        sequence: event.sequence,
                    });
                    if edges.len() > 250_000 {
                        return Err(
                            "Lock-order trace produces too many edges; reduce held-lock depth",
                        );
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
        .map(|edge| {
            json!({
                "before": edge.before,
                "after": edge.after,
                "thread_id": edge.thread_id,
                "sequence": edge.sequence
            })
        })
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
            "This endpoint analyzes supplied instrumentation traces. A separate live status endpoint covers only explicitly wrapped backend mutexes.",
            "A cycle is a potential lock-order deadlock, not proof that two threads deadlocked in the same execution.",
            "Trace completeness, lock identity stability, and correct acquire/release instrumentation are caller responsibilities."
        ]
    }))
}

pub async fn tracked_lock_status(
    State(_state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let edges = observed_lock_orders()
        .lock()
        .map(|observed| observed.clone())
        .unwrap_or_default();
    let mut events = Vec::with_capacity(edges.len().saturating_mul(4));
    let mut locks = BTreeSet::new();
    for (index, (before, after)) in edges.iter().enumerate() {
        locks.insert(before.clone());
        locks.insert(after.clone());
        let thread_id = format!("observed-order-{index}");
        events.push(LockTraceEvent {
            thread_id: thread_id.clone(),
            lock_id: before.clone(),
            operation: "acquire".into(),
            sequence: 1,
        });
        events.push(LockTraceEvent {
            thread_id: thread_id.clone(),
            lock_id: after.clone(),
            operation: "acquire".into(),
            sequence: 2,
        });
        events.push(LockTraceEvent {
            thread_id: thread_id.clone(),
            lock_id: after.clone(),
            operation: "release".into(),
            sequence: 3,
        });
        events.push(LockTraceEvent {
            thread_id,
            lock_id: before.clone(),
            operation: "release".into(),
            sequence: 4,
        });
    }
    let mut report =
        analyze(&events).unwrap_or_else(|message| json!({"status":"unavailable","reason":message}));
    if let Some(object) = report.as_object_mut() {
        object.insert("scope".into(), json!("live_tracked_backend_mutexes"));
        object.insert("tracked_lock_count".into(), json!(locks.len()));
        object.insert("observed_order_count".into(), json!(edges.len()));
        object.insert("telemetry_edge_limit".into(), json!(MAX_OBSERVED_LOCK_ORDERS));
        object.insert(
            "dropped_order_edge_count".into(),
            json!(DROPPED_LOCK_ORDER_EDGES.load(Ordering::Relaxed)),
        );
        object.insert("limitations".into(), json!([
            "Live tracking currently covers the explicitly wrapped AppState mutexes during HTTP request scopes.",
            "Unwrapped Tokio locks, std mutexes, OS locks, and background tasks outside request scopes are not observed.",
            "A cycle is a potential lock-order deadlock, not proof of a realized deadlock."
        ]));
    }
    Ok(Json(report))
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
    fn observed_lock_order_storage_has_a_strict_global_bound() {
        let mut observed = BTreeSet::new();
        for index in 0..MAX_OBSERVED_LOCK_ORDERS {
            insert_observed_edge(&mut observed, &format!("before-{index}"), "after");
        }
        assert_eq!(observed.len(), MAX_OBSERVED_LOCK_ORDERS);

        assert!(!insert_observed_edge(&mut observed, "one-more", "after"));
        assert_eq!(observed.len(), MAX_OBSERVED_LOCK_ORDERS);

        // Existing edges remain idempotent even after the cap is reached.
        assert!(insert_observed_edge(&mut observed, "before-0", "after"));
        assert_eq!(observed.len(), MAX_OBSERVED_LOCK_ORDERS);
    }

    #[tokio::test]
    async fn records_requested_lock_order_before_acquisition_can_block() {
        let before = "test-wait-held-lock";
        let requested = "test-wait-requested-lock";
        HELD_LOCKS
            .scope(RefCell::new(vec![before]), async {
                record_lock_wait(requested);
            })
            .await;
        let observed = observed_lock_orders().lock().unwrap().clone();
        assert!(observed.contains(&(before.to_string(), requested.to_string())));
    }

    #[tokio::test]
    async fn tracked_mutexes_record_nested_acquisition_order_across_request_scopes() {
        let first = TrackedMutex::new("test-tracked-lock-first", ());
        let second = TrackedMutex::new("test-tracked-lock-second", ());
        HELD_LOCKS
            .scope(RefCell::new(Vec::new()), async {
                let first_guard = first.lock().await;
                let second_guard = second.lock().await;
                drop(second_guard);
                drop(first_guard);
            })
            .await;
        HELD_LOCKS
            .scope(RefCell::new(Vec::new()), async {
                let second_guard = second.lock().await;
                let first_guard = first.lock().await;
                drop(first_guard);
                drop(second_guard);
            })
            .await;

        let observed = observed_lock_orders().lock().unwrap().clone();
        assert!(observed.contains(&(
            "test-tracked-lock-first".to_string(),
            "test-tracked-lock-second".to_string(),
        )));
        assert!(observed.contains(&(
            "test-tracked-lock-second".to_string(),
            "test-tracked-lock-first".to_string(),
        )));
    }

    #[tokio::test]
    async fn records_reacquisition_of_held_lock_as_self_deadlock_candidate() {
        let lock_id = "test-self-deadlock-lock";
        HELD_LOCKS
            .scope(RefCell::new(vec![lock_id]), async {
                record_lock_wait(lock_id);
            })
            .await;
        let observed = observed_lock_orders().lock().unwrap().clone();
        assert!(observed.contains(&(lock_id.to_string(), lock_id.to_string())));
    }

    #[test]
    fn detects_single_lock_reacquisition_cycle() {
        let events = vec![
            event("thread-1", "A", "acquire", 1),
            event("thread-1", "A", "acquire", 2),
        ];
        let report = analyze(&events).unwrap();
        assert_eq!(report["cycle_count"], 1);
        assert_eq!(
            report["potential_deadlock_cycles"][0],
            json!(["A", "A"])
        );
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
        assert_eq!(
            report["potential_deadlock_cycles"][0],
            json!(["A", "B", "A"])
        );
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
        ])
        .is_err());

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
