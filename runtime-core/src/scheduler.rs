use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum RequestClass {
    InteractiveChat,
    AgentExecution,
    AssetAnalysis,
    KnowledgeProcessing,
}
impl RequestClass {
    const fn base_priority(self) -> u8 {
        match self {
            Self::InteractiveChat => 0,
            Self::AgentExecution => 1,
            Self::AssetAnalysis => 2,
            Self::KnowledgeProcessing => 3,
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct RequestTicket(u64);
impl RequestTicket {
    pub const fn value(self) -> u64 {
        self.0
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScheduledRequest {
    pub ticket: RequestTicket,
    pub request_id: String,
    pub class: RequestClass,
    pub waited: Duration,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SchedulerConfig {
    pub max_queued_requests: usize,
    pub aging_interval: Duration,
    pub max_aging_steps: u8,
}
impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_queued_requests: 1024,
            aging_interval: Duration::from_secs(5),
            max_aging_steps: 3,
        }
    }
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SchedulerSnapshot {
    pub capacity: usize,
    pub queued: usize,
    pub interactive_chat: usize,
    pub agent_execution: usize,
    pub asset_analysis: usize,
    pub knowledge_processing: usize,
    pub oldest_wait: Duration,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SchedulerError {
    InvalidConfiguration,
    InvalidRequestId,
    QueueFull { capacity: usize },
    DuplicateRequestId(String),
    TicketExhausted,
}
impl std::fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid scheduler configuration"),
            Self::InvalidRequestId => f.write_str("request ID must not be empty"),
            Self::QueueFull { capacity } => {
                write!(f, "request queue is full (capacity {capacity})")
            }
            Self::DuplicateRequestId(id) => write!(f, "request is already queued: {id}"),
            Self::TicketExhausted => f.write_str("request ticket counter exhausted"),
        }
    }
}
impl std::error::Error for SchedulerError {}
#[derive(Clone, Debug)]
struct QueuedRequest {
    ticket: RequestTicket,
    request_id: String,
    class: RequestClass,
    enqueued_at: Instant,
}
#[derive(Debug)]
struct SchedulerState {
    next_ticket: u64,
    requests: Vec<QueuedRequest>,
}
#[derive(Clone, Debug)]
pub struct RequestScheduler {
    config: SchedulerConfig,
    state: Arc<Mutex<SchedulerState>>,
}
impl Default for RequestScheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default()).expect("default scheduler configuration is valid")
    }
}
impl RequestScheduler {
    pub fn new(config: SchedulerConfig) -> Result<Self, SchedulerError> {
        if config.max_queued_requests == 0 || config.aging_interval.is_zero() {
            return Err(SchedulerError::InvalidConfiguration);
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(SchedulerState {
                next_ticket: 1,
                requests: Vec::new(),
            })),
        })
    }
    pub fn enqueue(
        &self,
        request_id: impl Into<String>,
        class: RequestClass,
    ) -> Result<RequestTicket, SchedulerError> {
        self.enqueue_at(request_id, class, Instant::now())
    }
    pub fn enqueue_at(
        &self,
        request_id: impl Into<String>,
        class: RequestClass,
        now: Instant,
    ) -> Result<RequestTicket, SchedulerError> {
        let request_id = request_id.into();
        if request_id.trim().is_empty() {
            return Err(SchedulerError::InvalidRequestId);
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.requests.len() >= self.config.max_queued_requests {
            return Err(SchedulerError::QueueFull {
                capacity: self.config.max_queued_requests,
            });
        }
        if state.requests.iter().any(|r| r.request_id == request_id) {
            return Err(SchedulerError::DuplicateRequestId(request_id));
        }
        if state.next_ticket == 0 {
            return Err(SchedulerError::TicketExhausted);
        }
        let raw = state.next_ticket;
        state.next_ticket = raw.checked_add(1).unwrap_or(0);
        let ticket = RequestTicket(raw);
        state.requests.push(QueuedRequest {
            ticket,
            request_id,
            class,
            enqueued_at: now,
        });
        Ok(ticket)
    }
    pub fn dequeue_next(&self) -> Option<ScheduledRequest> {
        self.dequeue_next_at(Instant::now())
    }
    pub fn dequeue_next_at(&self, now: Instant) -> Option<ScheduledRequest> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let index = state
            .requests
            .iter()
            .enumerate()
            .min_by_key(|(_, r)| {
                let waited = now.saturating_duration_since(r.enqueued_at);
                let age = (waited.as_nanos() / self.config.aging_interval.as_nanos())
                    .min(u128::from(self.config.max_aging_steps)) as u8;
                (r.class.base_priority().saturating_sub(age), r.ticket.0)
            })
            .map(|(i, _)| i)?;
        let r = state.requests.swap_remove(index);
        Some(ScheduledRequest {
            ticket: r.ticket,
            request_id: r.request_id,
            class: r.class,
            waited: now.saturating_duration_since(r.enqueued_at),
        })
    }
    /// Restores a dequeued request without changing its ticket or original
    /// enqueue age. RuntimeCore uses this when a dispatch-time resource lease
    /// (for example, a conversation slot) is temporarily unavailable.
    pub fn requeue(&self, request: ScheduledRequest, now: Instant) -> Result<(), SchedulerError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.requests.len() >= self.config.max_queued_requests {
            return Err(SchedulerError::QueueFull {
                capacity: self.config.max_queued_requests,
            });
        }
        if state.requests.iter().any(|queued| {
            queued.ticket == request.ticket || queued.request_id == request.request_id
        }) {
            return Err(SchedulerError::DuplicateRequestId(request.request_id));
        }
        let enqueued_at = now.checked_sub(request.waited).unwrap_or(now);
        state.requests.push(QueuedRequest {
            ticket: request.ticket,
            request_id: request.request_id,
            class: request.class,
            enqueued_at,
        });
        Ok(())
    }

    /// Removes one specific queued request without disturbing other workers.
    pub fn dequeue_ticket(&self, ticket: RequestTicket) -> Option<ScheduledRequest> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let index = state
            .requests
            .iter()
            .position(|request| request.ticket == ticket)?;
        let request = state.requests.swap_remove(index);
        Some(ScheduledRequest {
            ticket: request.ticket,
            request_id: request.request_id,
            class: request.class,
            waited: Instant::now().saturating_duration_since(request.enqueued_at),
        })
    }

    pub fn cancel(&self, ticket: RequestTicket) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(i) = state.requests.iter().position(|r| r.ticket == ticket) else {
            return false;
        };
        state.requests.swap_remove(i);
        true
    }
    pub fn cancel_request(&self, id: &str) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(i) = state.requests.iter().position(|r| r.request_id == id) else {
            return false;
        };
        state.requests.swap_remove(i);
        true
    }
    pub fn snapshot(&self, now: Instant) -> SchedulerSnapshot {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut s = SchedulerSnapshot {
            capacity: self.config.max_queued_requests,
            queued: state.requests.len(),
            ..Default::default()
        };
        for r in &state.requests {
            match r.class {
                RequestClass::InteractiveChat => s.interactive_chat += 1,
                RequestClass::AgentExecution => s.agent_execution += 1,
                RequestClass::AssetAnalysis => s.asset_analysis += 1,
                RequestClass::KnowledgeProcessing => s.knowledge_processing += 1,
            }
            s.oldest_wait = s
                .oldest_wait
                .max(now.saturating_duration_since(r.enqueued_at));
        }
        s
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn scheduler(cap: usize) -> RequestScheduler {
        RequestScheduler::new(SchedulerConfig {
            max_queued_requests: cap,
            aging_interval: Duration::from_secs(10),
            max_aging_steps: 3,
        })
        .unwrap()
    }
    #[test]
    fn queue_capacity_is_bounded() {
        let s = scheduler(1);
        s.enqueue("a", RequestClass::InteractiveChat).unwrap();
        assert_eq!(
            s.enqueue("b", RequestClass::InteractiveChat).unwrap_err(),
            SchedulerError::QueueFull { capacity: 1 }
        );
    }
    #[test]
    fn duplicate_ids_are_rejected() {
        let s = scheduler(4);
        s.enqueue("x", RequestClass::AgentExecution).unwrap();
        assert_eq!(
            s.enqueue("x", RequestClass::KnowledgeProcessing)
                .unwrap_err(),
            SchedulerError::DuplicateRequestId("x".into())
        );
    }
    #[test]
    fn interactive_precedes_background() {
        let s = scheduler(4);
        let t = Instant::now();
        s.enqueue_at("k", RequestClass::KnowledgeProcessing, t)
            .unwrap();
        s.enqueue_at("c", RequestClass::InteractiveChat, t).unwrap();
        assert_eq!(s.dequeue_next_at(t).unwrap().request_id, "c");
        assert_eq!(s.dequeue_next_at(t).unwrap().request_id, "k");
    }
    #[test]
    fn aging_promotes_old_work() {
        let s = scheduler(4);
        let t = Instant::now();
        s.enqueue_at("old", RequestClass::KnowledgeProcessing, t)
            .unwrap();
        s.enqueue_at(
            "new",
            RequestClass::InteractiveChat,
            t + Duration::from_secs(31),
        )
        .unwrap();
        assert_eq!(
            s.dequeue_next_at(t + Duration::from_secs(31))
                .unwrap()
                .request_id,
            "old"
        );
    }
    #[test]
    fn fifo_breaks_priority_ties() {
        let s = scheduler(4);
        let t = Instant::now();
        s.enqueue_at("a", RequestClass::AgentExecution, t).unwrap();
        s.enqueue_at("b", RequestClass::AgentExecution, t).unwrap();
        assert_eq!(s.dequeue_next_at(t).unwrap().request_id, "a");
    }
    #[test]
    fn requeue_preserves_ticket_class_and_original_wait_age() {
        let s = scheduler(2);
        let start = Instant::now();
        let ticket = s
            .enqueue_at("restore", RequestClass::KnowledgeProcessing, start)
            .unwrap();
        let scheduled = s.dequeue_next_at(start + Duration::from_secs(7)).unwrap();
        assert_eq!(scheduled.ticket, ticket);
        s.requeue(scheduled, start + Duration::from_secs(8))
            .unwrap();
        let restored = s.dequeue_next_at(start + Duration::from_secs(9)).unwrap();
        assert_eq!(restored.ticket, ticket);
        assert_eq!(restored.class, RequestClass::KnowledgeProcessing);
        assert_eq!(restored.waited, Duration::from_secs(8));
    }

    #[test]
    fn dequeue_ticket_selects_only_the_requested_work_item() {
        let s = scheduler(4);
        let first = s.enqueue("first", RequestClass::AgentExecution).unwrap();
        let second = s.enqueue("second", RequestClass::InteractiveChat).unwrap();
        let selected = s.dequeue_ticket(first).unwrap();
        assert_eq!(selected.ticket, first);
        assert_eq!(selected.request_id, "first");
        assert_eq!(s.dequeue_next().unwrap().ticket, second);
        assert!(s.dequeue_ticket(first).is_none());
    }

    #[test]
    fn cancellation_releases_capacity() {
        let s = scheduler(1);
        let id = s.enqueue("x", RequestClass::AssetAnalysis).unwrap();
        assert!(s.cancel(id));
        assert!(!s.cancel(id));
        assert!(s.enqueue("y", RequestClass::InteractiveChat).is_ok());
    }
    #[test]
    fn snapshot_counts_classes_and_wait() {
        let s = scheduler(4);
        let t = Instant::now();
        s.enqueue_at("c", RequestClass::InteractiveChat, t).unwrap();
        s.enqueue_at(
            "k",
            RequestClass::KnowledgeProcessing,
            t + Duration::from_secs(4),
        )
        .unwrap();
        let x = s.snapshot(t + Duration::from_secs(9));
        assert_eq!(x.queued, 2);
        assert_eq!(x.interactive_chat, 1);
        assert_eq!(x.knowledge_processing, 1);
        assert_eq!(x.oldest_wait, Duration::from_secs(9));
    }
    #[test]
    fn invalid_config_is_rejected() {
        assert_eq!(
            RequestScheduler::new(SchedulerConfig {
                max_queued_requests: 0,
                aging_interval: Duration::from_secs(1),
                max_aging_steps: 1
            })
            .unwrap_err(),
            SchedulerError::InvalidConfiguration
        );
    }
}
