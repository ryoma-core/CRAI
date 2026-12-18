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

    pub fn enqueue(
        &self,
        request_id: impl Into<String>,
        class: RequestClass,
    ) -> Result<RequestTicket, SchedulerError> {
        self.enqueue_at(request_id, class, Instant::now())
    }

    /// The explicit timestamp variant makes queue-aging behavior deterministic in tests.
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

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.requests.len() >= self.config.max_queued_requests {
            return Err(SchedulerError::QueueFull {
                capacity: self.config.max_queued_requests,
            });
        }
        if state
            .requests
            .iter()
            .any(|request| request.request_id == request_id)
        {
            return Err(SchedulerError::DuplicateRequestId(request_id));
        }

        let next_ticket = state
            .next_ticket
            .checked_add(1)
            .ok_or(SchedulerError::TicketExhausted)?;
        let ticket = RequestTicket(state.next_ticket);
        state.next_ticket = next_ticket;
        state.requests.push(QueuedRequest {
            ticket,
            request_id,
            class,
            enqueued_at: now,
        });
        Ok(ticket)
    }

    /// Selects the highest effective priority; equal priorities retain FIFO order.
    /// Aging is bounded so old background work cannot permanently monopolize the queue.
    pub fn dequeue_next(&self) -> Option<ScheduledRequest> {
        self.dequeue_next_at(Instant::now())
    }

    pub fn dequeue_next_at(&self, now: Instant) -> Option<ScheduledRequest> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let selected = state
            .requests
            .iter()
            .enumerate()
            .min_by_key(|(_, request)| {
                let waited = now.saturating_duration_since(request.enqueued_at);
                let steps = (waited.as_nanos() / self.config.aging_interval.as_nanos())
                    .min(u128::from(self.config.max_aging_steps)) as u8;
                let effective_priority = request.class.base_priority().saturating_sub(steps);
                (effective_priority, request.ticket.0)
            })
            .map(|(index, _)| index)?;

        let request = state.requests.swap_remove(selected);
        Some(ScheduledRequest {
            ticket: request.ticket,
            request_id: request.request_id,
            class: request.class,
            waited: now.saturating_duration_since(request.enqueued_at),
        })
    }

    pub fn cancel(&self, ticket: RequestTicket) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(index) = state
            .requests
            .iter()
            .position(|request| request.ticket == ticket)
        else {
            return false;
        };
        state.requests.swap_remove(index);
        true
    }

    pub fn cancel_request(&self, request_id: &str) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(index) = state
            .requests
            .iter()
            .position(|request| request.request_id == request_id)
        else {
            return false;
        };
        state.requests.swap_remove(index);
        true
    }

    pub fn snapshot(&self, now: Instant) -> SchedulerSnapshot {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut snapshot = SchedulerSnapshot {
            capacity: self.config.max_queued_requests,
            queued: state.requests.len(),
            ..SchedulerSnapshot::default()
        };

        for request in &state.requests {
            match request.class {
                RequestClass::InteractiveChat => snapshot.interactive_chat += 1,
                RequestClass::AgentExecution => snapshot.agent_execution += 1,
                RequestClass::AssetAnalysis => snapshot.asset_analysis += 1,
                RequestClass::KnowledgeProcessing => snapshot.knowledge_processing += 1,
            }
            snapshot.oldest_wait = snapshot
                .oldest_wait
                .max(now.saturating_duration_since(request.enqueued_at));
        }
        snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler(capacity: usize) -> RequestScheduler {
        RequestScheduler::new(SchedulerConfig {
            max_queued_requests: capacity,
            aging_interval: Duration::from_secs(10),
            max_aging_steps: 3,
        })
        .unwrap()
    }

    #[test]
    fn queue_capacity_is_hard_bounded() {
        let scheduler = scheduler(1);
        scheduler
            .enqueue("first", RequestClass::InteractiveChat)
            .unwrap();
        assert_eq!(
            scheduler
                .enqueue("second", RequestClass::InteractiveChat)
                .unwrap_err(),
            SchedulerError::QueueFull { capacity: 1 }
        );
    }

    #[test]
    fn duplicate_request_ids_are_rejected_while_queued() {
        let scheduler = scheduler(4);
        scheduler
            .enqueue("same", RequestClass::AgentExecution)
            .unwrap();
        assert_eq!(
            scheduler
                .enqueue("same", RequestClass::KnowledgeProcessing)
                .unwrap_err(),
            SchedulerError::DuplicateRequestId("same".into())
        );
    }

    #[test]
    fn interactive_requests_precede_background_work() {
        let scheduler = scheduler(4);
        let now = Instant::now();
        scheduler
            .enqueue_at("knowledge", RequestClass::KnowledgeProcessing, now)
            .unwrap();
        scheduler
            .enqueue_at("chat", RequestClass::InteractiveChat, now)
            .unwrap();
        assert_eq!(scheduler.dequeue_next_at(now).unwrap().request_id, "chat");
        assert_eq!(
            scheduler.dequeue_next_at(now).unwrap().request_id,
            "knowledge"
        );
    }

    #[test]
    fn aging_promotes_old_background_requests() {
        let scheduler = scheduler(4);
        let start = Instant::now();
        scheduler
            .enqueue_at("old-knowledge", RequestClass::KnowledgeProcessing, start)
            .unwrap();
        scheduler
            .enqueue_at(
                "new-chat",
                RequestClass::InteractiveChat,
                start + Duration::from_secs(31),
            )
            .unwrap();
        let selected = scheduler
            .dequeue_next_at(start + Duration::from_secs(31))
            .unwrap();
        assert_eq!(selected.request_id, "old-knowledge");
    }

    #[test]
    fn fifo_is_preserved_when_effective_priorities_match() {
        let scheduler = scheduler(4);
        let now = Instant::now();
        scheduler
            .enqueue_at("first", RequestClass::AgentExecution, now)
            .unwrap();
        scheduler
            .enqueue_at("second", RequestClass::AgentExecution, now)
            .unwrap();
        assert_eq!(scheduler.dequeue_next_at(now).unwrap().request_id, "first");
    }

    #[test]
    fn cancellation_releases_queue_capacity() {
        let scheduler = scheduler(1);
        let ticket = scheduler
            .enqueue("cancel-me", RequestClass::AssetAnalysis)
            .unwrap();
        assert!(scheduler.cancel(ticket));
        assert!(!scheduler.cancel(ticket));
        assert!(scheduler
            .enqueue("replacement", RequestClass::InteractiveChat)
            .is_ok());
    }

    #[test]
    fn snapshot_reports_per_class_counts_and_oldest_wait() {
        let scheduler = scheduler(4);
        let start = Instant::now();
        scheduler
            .enqueue_at("chat", RequestClass::InteractiveChat, start)
            .unwrap();
        scheduler
            .enqueue_at(
                "knowledge",
                RequestClass::KnowledgeProcessing,
                start + Duration::from_secs(4),
            )
            .unwrap();
        let snapshot = scheduler.snapshot(start + Duration::from_secs(9));
        assert_eq!(snapshot.queued, 2);
        assert_eq!(snapshot.interactive_chat, 1);
        assert_eq!(snapshot.knowledge_processing, 1);
        assert_eq!(snapshot.oldest_wait, Duration::from_secs(9));
    }

    #[test]
    fn invalid_scheduler_configuration_is_rejected() {
        assert_eq!(
            RequestScheduler::new(SchedulerConfig {
                max_queued_requests: 0,
                aging_interval: Duration::from_secs(1),
                max_aging_steps: 1,
            })
            .unwrap_err(),
            SchedulerError::InvalidConfiguration
        );
    }
}
