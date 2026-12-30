//! Bounded, model-independent Expert prefetch queue.
//!
//! The queue plans and leases work only. It does not spawn workers, read weights,
//! allocate memory, or submit GPU transfers. A backend adapter owns those steps.

use std::collections::{BinaryHeap, HashMap};
use std::sync::{Arc, Mutex};

use crate::expert_cache::ExpertId;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum PrefetchPriority {
    Background = 0,
    Predicted = 1,
    Imminent = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct PrefetchId(u64);

impl PrefetchId {
    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrefetchConfig {
    pub max_queued_items: usize,
    pub max_queued_bytes: u64,
    pub max_in_flight_items: usize,
    pub max_in_flight_bytes: u64,
}

impl Default for PrefetchConfig {
    fn default() -> Self {
        Self {
            max_queued_items: 128,
            max_queued_bytes: 512 * 1024 * 1024,
            max_in_flight_items: 4,
            max_in_flight_bytes: 256 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PrefetchSnapshot {
    pub queued_items: usize,
    pub queued_bytes: u64,
    pub in_flight_items: usize,
    pub in_flight_bytes: u64,
    pub deduplicated_requests: u64,
    pub rejected_requests: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PrefetchError {
    InvalidConfiguration,
    ZeroBytes,
    CapacityExceeded {
        requested_bytes: u64,
        available_bytes: u64,
    },
    QueueFull {
        capacity: usize,
    },
    InFlightFull {
        capacity: usize,
    },
    IdExhausted,
    UnknownRequest(PrefetchId),
    AlreadyCompleted(PrefetchId),
    Poisoned,
    ArithmeticOverflow,
}

impl std::fmt::Display for PrefetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid prefetch queue configuration"),
            Self::ZeroBytes => f.write_str("prefetch byte estimate must be non-zero"),
            Self::CapacityExceeded { requested_bytes, available_bytes } => write!(f, "prefetch byte budget exceeded: requested {requested_bytes}, {available_bytes} available"),
            Self::QueueFull { capacity } => write!(f, "prefetch queue item limit reached ({capacity})"),
            Self::InFlightFull { capacity } => write!(f, "prefetch in-flight item limit reached ({capacity})"),
            Self::IdExhausted => f.write_str("prefetch ID counter exhausted"),
            Self::UnknownRequest(id) => write!(f, "unknown prefetch request {}", id.0),
            Self::AlreadyCompleted(id) => write!(f, "prefetch request {} is already completed", id.0),
            Self::Poisoned => f.write_str("prefetch queue lock is poisoned"),
            Self::ArithmeticOverflow => f.write_str("prefetch queue accounting overflow"),
        }
    }
}
impl std::error::Error for PrefetchError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrefetchRequest {
    pub id: PrefetchId,
    pub expert: ExpertId,
    pub estimated_bytes: u64,
    pub priority: PrefetchPriority,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QueueEntry {
    request: PrefetchRequest,
    sequence: u64,
}
impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.request
            .priority
            .cmp(&other.request.priority)
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}
impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn compact_queue_if_needed(state: &mut State) {
    // Priority promotion and cancellation leave obsolete heap nodes behind.
    // Keep lazy cleanup cheap, but bound churn from repeated enqueue/cancel cycles.
    let threshold = state.queued.len().saturating_mul(2).saturating_add(32);
    if state.queue.len() > threshold {
        state.queue = state.queued.values().copied().collect();
    }
}

#[derive(Default)]
struct State {
    next_id: u64,
    next_sequence: u64,
    queue: BinaryHeap<QueueEntry>,
    queued: HashMap<ExpertId, QueueEntry>,
    in_flight: HashMap<PrefetchId, PrefetchRequest>,
    in_flight_experts: HashMap<ExpertId, PrefetchId>,
    queued_bytes: u64,
    in_flight_bytes: u64,
    deduplicated_requests: u64,
    rejected_requests: u64,
}

#[derive(Clone)]
pub struct ExpertPrefetchScheduler {
    config: PrefetchConfig,
    state: Arc<Mutex<State>>,
}
impl std::fmt::Debug for ExpertPrefetchScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpertPrefetchScheduler")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl ExpertPrefetchScheduler {
    pub fn new(config: PrefetchConfig) -> Result<Self, PrefetchError> {
        if config.max_queued_items == 0
            || config.max_queued_bytes == 0
            || config.max_in_flight_items == 0
            || config.max_in_flight_bytes == 0
        {
            return Err(PrefetchError::InvalidConfiguration);
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(State {
                next_id: 1,
                next_sequence: 1,
                ..State::default()
            })),
        })
    }

    /// Enqueues an Expert prediction. Repeated queued predictions are coalesced:
    /// priority is raised, while the original byte reservation is retained.
    pub fn enqueue(
        &self,
        expert: ExpertId,
        estimated_bytes: u64,
        priority: PrefetchPriority,
    ) -> Result<PrefetchId, PrefetchError> {
        if estimated_bytes == 0 {
            return Err(PrefetchError::ZeroBytes);
        }
        let mut state = self.state.lock().map_err(|_| PrefetchError::Poisoned)?;
        if let Some(existing_id) = state.in_flight_experts.get(&expert).copied() {
            state.deduplicated_requests = state.deduplicated_requests.saturating_add(1);
            return Ok(existing_id);
        }
        if let Some(existing) = state.queued.get(&expert).copied() {
            state.deduplicated_requests = state.deduplicated_requests.saturating_add(1);
            if priority <= existing.request.priority {
                return Ok(existing.request.id);
            }
            let replacement = QueueEntry {
                request: PrefetchRequest {
                    priority,
                    ..existing.request
                },
                sequence: existing.sequence,
            };
            state.queued.insert(expert, replacement);
            state.queue.push(replacement);
            compact_queue_if_needed(&mut state);
            return Ok(existing.request.id);
        }
        if state.queued.len() >= self.config.max_queued_items {
            state.rejected_requests = state.rejected_requests.saturating_add(1);
            return Err(PrefetchError::QueueFull {
                capacity: self.config.max_queued_items,
            });
        }
        let next_bytes = state
            .queued_bytes
            .checked_add(estimated_bytes)
            .ok_or(PrefetchError::ArithmeticOverflow)?;
        if next_bytes > self.config.max_queued_bytes {
            state.rejected_requests = state.rejected_requests.saturating_add(1);
            return Err(PrefetchError::CapacityExceeded {
                requested_bytes: estimated_bytes,
                available_bytes: self
                    .config
                    .max_queued_bytes
                    .saturating_sub(state.queued_bytes),
            });
        }
        if state.next_id == 0 || state.next_sequence == 0 {
            return Err(PrefetchError::IdExhausted);
        }
        let id = PrefetchId(state.next_id);
        state.next_id = state.next_id.checked_add(1).unwrap_or(0);
        let sequence = state.next_sequence;
        state.next_sequence = sequence.checked_add(1).unwrap_or(0);
        let entry = QueueEntry {
            request: PrefetchRequest {
                id,
                expert,
                estimated_bytes,
                priority,
            },
            sequence,
        };
        state.queued_bytes = next_bytes;
        state.queued.insert(expert, entry);
        state.queue.push(entry);
        compact_queue_if_needed(&mut state);
        Ok(id)
    }

    /// Promotes the highest-priority queued item when in-flight limits allow it.
    pub fn take_next(&self) -> Result<Option<PrefetchLease>, PrefetchError> {
        let mut state = self.state.lock().map_err(|_| PrefetchError::Poisoned)?;
        if state.in_flight.len() >= self.config.max_in_flight_items {
            return Ok(None);
        }
        loop {
            let Some(entry) = state.queue.pop() else {
                return Ok(None);
            };
            let Some(current) = state.queued.get(&entry.request.expert) else {
                continue;
            };
            if current.request.id != entry.request.id
                || current.request.priority != entry.request.priority
            {
                continue;
            }
            let next_bytes = state
                .in_flight_bytes
                .checked_add(entry.request.estimated_bytes)
                .ok_or(PrefetchError::ArithmeticOverflow)?;
            if next_bytes > self.config.max_in_flight_bytes {
                // Do not let a large high-priority item block smaller work that fits.
                let mut deferred = vec![entry];
                let mut selected = None;
                while let Some(candidate) = state.queue.pop() {
                    let Some(current) = state.queued.get(&candidate.request.expert) else {
                        continue;
                    };
                    if current.request.id != candidate.request.id
                        || current.request.priority != candidate.request.priority
                    {
                        continue;
                    }
                    let candidate_total = state
                        .in_flight_bytes
                        .checked_add(candidate.request.estimated_bytes)
                        .ok_or(PrefetchError::ArithmeticOverflow)?;
                    if candidate_total <= self.config.max_in_flight_bytes {
                        selected = Some(candidate);
                        break;
                    }
                    deferred.push(candidate);
                }
                for candidate in deferred {
                    state.queue.push(candidate);
                }
                let Some(candidate) = selected else {
                    return Ok(None);
                };
                let next_bytes = state
                    .in_flight_bytes
                    .checked_add(candidate.request.estimated_bytes)
                    .ok_or(PrefetchError::ArithmeticOverflow)?;
                state.queued.remove(&candidate.request.expert);
                state.queued_bytes = state
                    .queued_bytes
                    .saturating_sub(candidate.request.estimated_bytes);
                state.in_flight_bytes = next_bytes;
                state
                    .in_flight
                    .insert(candidate.request.id, candidate.request);
                state
                    .in_flight_experts
                    .insert(candidate.request.expert, candidate.request.id);
                compact_queue_if_needed(&mut state);
                return Ok(Some(PrefetchLease {
                    scheduler: self.clone(),
                    request: candidate.request,
                    active: true,
                }));
            }
            state.queued.remove(&entry.request.expert);
            state.queued_bytes = state
                .queued_bytes
                .saturating_sub(entry.request.estimated_bytes);
            state.in_flight_bytes = next_bytes;
            state.in_flight.insert(entry.request.id, entry.request);
            state
                .in_flight_experts
                .insert(entry.request.expert, entry.request.id);
            compact_queue_if_needed(&mut state);
            return Ok(Some(PrefetchLease {
                scheduler: self.clone(),
                request: entry.request,
                active: true,
            }));
        }
    }

    pub fn cancel_queued(&self, expert: ExpertId) -> Result<bool, PrefetchError> {
        let mut state = self.state.lock().map_err(|_| PrefetchError::Poisoned)?;
        let Some(entry) = state.queued.remove(&expert) else {
            return Ok(false);
        };
        state.queued_bytes = state
            .queued_bytes
            .saturating_sub(entry.request.estimated_bytes);
        compact_queue_if_needed(&mut state);
        Ok(true)
    }

    pub fn complete(&self, id: PrefetchId) -> Result<(), PrefetchError> {
        let mut state = self.state.lock().map_err(|_| PrefetchError::Poisoned)?;
        let request = state
            .in_flight
            .remove(&id)
            .ok_or(PrefetchError::UnknownRequest(id))?;
        state.in_flight_experts.remove(&request.expert);
        state.in_flight_bytes = state
            .in_flight_bytes
            .saturating_sub(request.estimated_bytes);
        Ok(())
    }

    fn abandon_unsubmitted(&self, id: PrefetchId) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(request) = state.in_flight.remove(&id) {
            state.in_flight_experts.remove(&request.expert);
            state.in_flight_bytes = state
                .in_flight_bytes
                .saturating_sub(request.estimated_bytes);
        }
    }

    pub fn snapshot(&self) -> PrefetchSnapshot {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        PrefetchSnapshot {
            queued_items: state.queued.len(),
            queued_bytes: state.queued_bytes,
            in_flight_items: state.in_flight.len(),
            in_flight_bytes: state.in_flight_bytes,
            deduplicated_requests: state.deduplicated_requests,
            rejected_requests: state.rejected_requests,
        }
    }
}

pub struct PrefetchLease {
    scheduler: ExpertPrefetchScheduler,
    request: PrefetchRequest,
    active: bool,
}
impl std::fmt::Debug for PrefetchLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrefetchLease")
            .field("request", &self.request)
            .field("active", &self.active)
            .finish()
    }
}
impl PrefetchLease {
    pub fn request(&self) -> PrefetchRequest {
        self.request
    }

    /// Releases in-flight accounting after the backend reports prefetch completion.
    pub fn complete(mut self) -> Result<(), PrefetchError> {
        self.scheduler.complete(self.request.id)?;
        self.active = false;
        Ok(())
    }

    /// Cancels a lease that has not been submitted to a backend worker.
    pub fn cancel(mut self) {
        self.scheduler.abandon_unsubmitted(self.request.id);
        self.active = false;
    }
}
impl Drop for PrefetchLease {
    fn drop(&mut self) {
        if self.active {
            // This lease represents work not yet handed to a backend. Once submitted,
            // the backend must retain the lease until completion instead of dropping it.
            self.scheduler.abandon_unsubmitted(self.request.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler() -> ExpertPrefetchScheduler {
        ExpertPrefetchScheduler::new(PrefetchConfig {
            max_queued_items: 3,
            max_queued_bytes: 100,
            max_in_flight_items: 1,
            max_in_flight_bytes: 64,
        })
        .unwrap()
    }

    #[test]
    fn higher_priority_deduplicated_request_replaces_queue_entry() {
        let s = scheduler();
        let id = s
            .enqueue(ExpertId::new(0, 1), 32, PrefetchPriority::Background)
            .unwrap();
        let same = s
            .enqueue(ExpertId::new(0, 1), 32, PrefetchPriority::Imminent)
            .unwrap();
        assert_eq!(id, same);
        assert_eq!(s.snapshot().deduplicated_requests, 1);
        let lease = s.take_next().unwrap().unwrap();
        assert_eq!(lease.request().priority, PrefetchPriority::Imminent);
        lease.complete().unwrap();
    }

    #[test]
    fn queue_is_bounded_by_items_and_bytes() {
        let s = scheduler();
        s.enqueue(ExpertId::new(0, 1), 60, PrefetchPriority::Predicted)
            .unwrap();
        assert!(matches!(
            s.enqueue(ExpertId::new(1, 1), 50, PrefetchPriority::Predicted),
            Err(PrefetchError::CapacityExceeded { .. })
        ));
        assert!(matches!(
            s.enqueue(ExpertId::new(2, 1), 41, PrefetchPriority::Predicted),
            Err(PrefetchError::CapacityExceeded { .. })
        ));
    }

    #[test]
    fn priority_then_fifo_order_is_deterministic() {
        let s = scheduler();
        let first = ExpertId::new(0, 1);
        let second = ExpertId::new(0, 2);
        let third = ExpertId::new(0, 3);
        s.enqueue(first, 8, PrefetchPriority::Predicted).unwrap();
        s.enqueue(second, 8, PrefetchPriority::Imminent).unwrap();
        s.enqueue(third, 8, PrefetchPriority::Imminent).unwrap();
        let lease = s.take_next().unwrap().unwrap();
        assert_eq!(lease.request().expert, second);
        lease.complete().unwrap();
        let lease = s.take_next().unwrap().unwrap();
        assert_eq!(lease.request().expert, third);
    }

    #[test]
    fn oversized_high_priority_item_does_not_block_smaller_prefetch() {
        let s = ExpertPrefetchScheduler::new(PrefetchConfig {
            max_queued_items: 3,
            max_queued_bytes: 128,
            max_in_flight_items: 1,
            max_in_flight_bytes: 64,
        })
        .unwrap();
        let large = ExpertId::new(0, 8);
        let small = ExpertId::new(0, 9);
        s.enqueue(large, 80, PrefetchPriority::Imminent).unwrap();
        s.enqueue(small, 24, PrefetchPriority::Predicted).unwrap();
        let lease = s.take_next().unwrap().unwrap();
        assert_eq!(lease.request().expert, small);
        lease.complete().unwrap();
        assert_eq!(s.snapshot().queued_items, 1);
    }

    #[test]
    fn in_flight_expert_is_deduplicated() {
        let s = scheduler();
        let expert = ExpertId::new(4, 2);
        let id = s.enqueue(expert, 16, PrefetchPriority::Predicted).unwrap();
        let lease = s.take_next().unwrap().unwrap();
        let duplicate = s.enqueue(expert, 16, PrefetchPriority::Imminent).unwrap();
        assert_eq!(id, duplicate);
        assert_eq!(s.snapshot().queued_items, 0);
        assert_eq!(s.snapshot().in_flight_items, 1);
        lease.complete().unwrap();
    }

    #[test]
    fn cancellation_and_completion_release_in_flight_bytes() {
        let s = scheduler();
        s.enqueue(first_id(), 32, PrefetchPriority::Predicted)
            .unwrap();
        let lease = s.take_next().unwrap().unwrap();
        assert_eq!(s.snapshot().in_flight_bytes, 32);
        lease.cancel();
        assert_eq!(s.snapshot().in_flight_bytes, 0);
    }

    fn first_id() -> ExpertId {
        ExpertId::new(1, 7)
    }

    #[test]
    fn repeated_enqueue_cancel_cycles_keep_heap_tombstones_bounded() {
        let s = scheduler();
        for index in 0..1_000 {
            let expert = ExpertId::new(9, index);
            s.enqueue(expert, 8, PrefetchPriority::Predicted).unwrap();
            assert!(s.cancel_queued(expert).unwrap());
        }
        let state = s.state.lock().unwrap();
        assert!(state.queue.len() <= 32);
        assert_eq!(state.queued.len(), 0);
        drop(state);
        assert!(s.take_next().unwrap().is_none());
    }

    #[test]
    fn dropping_unsubmitted_lease_releases_reservation() {
        let s = scheduler();
        s.enqueue(first_id(), 16, PrefetchPriority::Predicted)
            .unwrap();
        let lease = s.take_next().unwrap().unwrap();
        drop(lease);
        assert_eq!(s.snapshot().in_flight_items, 0);
    }
}
