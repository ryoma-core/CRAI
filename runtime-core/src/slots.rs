use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConversationClass {
    InteractiveChat,
    SideRequest,
    AgentTask,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConversationSlotConfig {
    pub capacity: usize,
    pub keep_interactive_for: Duration,
    pub minimum_cached_tokens_to_protect: u64,
}
impl Default for ConversationSlotConfig {
    fn default() -> Self {
        Self {
            capacity: 2,
            keep_interactive_for: Duration::from_secs(600),
            minimum_cached_tokens_to_protect: 2048,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConversationSlotError {
    InvalidConfiguration,
    InvalidSessionId,
    SessionAlreadyActive(String),
    NoEvictableSlot,
    StaleLease,
}
impl std::fmt::Display for ConversationSlotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => {
                f.write_str("conversation slot capacity must be non-zero")
            }
            Self::InvalidSessionId => f.write_str("conversation session ID must not be empty"),
            Self::SessionAlreadyActive(id) => {
                write!(f, "conversation already has an active slot lease: {id}")
            }
            Self::NoEvictableSlot => f.write_str("all conversation slots are active or protected"),
            Self::StaleLease => f.write_str("conversation slot lease no longer owns its slot"),
        }
    }
}
impl std::error::Error for ConversationSlotError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationSlotSnapshot {
    pub slot_index: usize,
    pub session_id: String,
    pub class: ConversationClass,
    pub active: bool,
    pub cached_tokens: u64,
    pub last_used: Instant,
}

#[derive(Clone, Debug)]
struct SlotRecord {
    session_id: String,
    class: ConversationClass,
    active: bool,
    cached_tokens: u64,
    last_used: Instant,
}
#[derive(Debug)]
struct SlotState {
    slots: Vec<Option<SlotRecord>>,
}

#[derive(Clone, Debug)]
pub struct ConversationSlotManager {
    config: ConversationSlotConfig,
    state: Arc<Mutex<SlotState>>,
}

impl ConversationSlotManager {
    pub fn new(config: ConversationSlotConfig) -> Result<Self, ConversationSlotError> {
        if config.capacity == 0 {
            return Err(ConversationSlotError::InvalidConfiguration);
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(SlotState {
                slots: vec![None; config.capacity],
            })),
        })
    }

    /// Reuses a session's cached slot, otherwise chooses a free slot or an LRU idle slot.
    /// Side requests do not evict a recently used interactive conversation.
    pub fn acquire(
        &self,
        session_id: impl Into<String>,
        class: ConversationClass,
        now: Instant,
    ) -> Result<ConversationSlotLease, ConversationSlotError> {
        let session_id = session_id.into();
        if session_id.trim().is_empty() {
            return Err(ConversationSlotError::InvalidSessionId);
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        if let Some((index, record)) = state.slots.iter_mut().enumerate().find_map(|(i, slot)| {
            slot.as_mut()
                .filter(|r| r.session_id == session_id)
                .map(|r| (i, r))
        }) {
            if record.active {
                return Err(ConversationSlotError::SessionAlreadyActive(session_id));
            }
            record.active = true;
            record.class = class;
            record.last_used = now;
            return Ok(ConversationSlotLease {
                state: self.state.clone(),
                slot_index: index,
                session_id,
                active: true,
            });
        }

        let free = state.slots.iter().position(Option::is_none);
        let selected = if let Some(index) = free {
            index
        } else {
            state
                .slots
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| {
                    let record = slot.as_ref()?;
                    if record.active {
                        return None;
                    }
                    let recently_used_chat = class == ConversationClass::SideRequest
                        && record.class == ConversationClass::InteractiveChat
                        && record.cached_tokens >= self.config.minimum_cached_tokens_to_protect
                        && now.saturating_duration_since(record.last_used)
                            < self.config.keep_interactive_for;
                    if recently_used_chat {
                        return None;
                    }
                    Some((index, record.last_used))
                })
                .min_by_key(|(_, last_used)| *last_used)
                .map(|(index, _)| index)
                .ok_or(ConversationSlotError::NoEvictableSlot)?
        };

        state.slots[selected] = Some(SlotRecord {
            session_id: session_id.clone(),
            class,
            active: true,
            cached_tokens: 0,
            last_used: now,
        });
        Ok(ConversationSlotLease {
            state: self.state.clone(),
            slot_index: selected,
            session_id,
            active: true,
        })
    }

    pub fn snapshot(&self) -> Vec<ConversationSlotSnapshot> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .slots
            .iter()
            .enumerate()
            .filter_map(|(slot_index, slot)| {
                slot.as_ref().map(|r| ConversationSlotSnapshot {
                    slot_index,
                    session_id: r.session_id.clone(),
                    class: r.class,
                    active: r.active,
                    cached_tokens: r.cached_tokens,
                    last_used: r.last_used,
                })
            })
            .collect()
    }
}

#[derive(Debug)]
pub struct ConversationSlotLease {
    state: Arc<Mutex<SlotState>>,
    slot_index: usize,
    session_id: String,
    active: bool,
}
impl ConversationSlotLease {
    pub fn slot_index(&self) -> usize {
        self.slot_index
    }
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn set_cached_tokens(&self, cached_tokens: u64) -> Result<(), ConversationSlotError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(Some(record)) = state.slots.get_mut(self.slot_index) else {
            return Err(ConversationSlotError::StaleLease);
        };
        if record.session_id != self.session_id || !record.active {
            return Err(ConversationSlotError::StaleLease);
        }
        record.cached_tokens = cached_tokens;
        Ok(())
    }

    pub fn release_at(mut self, now: Instant) {
        self.release_inner(now);
    }

    fn release_inner(&mut self, now: Instant) {
        if !self.active {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(Some(record)) = state.slots.get_mut(self.slot_index) {
            if record.session_id == self.session_id {
                record.active = false;
                record.last_used = now;
            }
        }
        self.active = false;
    }
}
impl Drop for ConversationSlotLease {
    fn drop(&mut self) {
        self.release_inner(Instant::now());
    }
}

impl Default for ConversationSlotManager {
    fn default() -> Self {
        Self::new(ConversationSlotConfig::default()).expect("default slot config is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager(capacity: usize) -> ConversationSlotManager {
        ConversationSlotManager::new(ConversationSlotConfig {
            capacity,
            keep_interactive_for: Duration::from_secs(600),
            minimum_cached_tokens_to_protect: 2048,
        })
        .unwrap()
    }

    #[test]
    fn reacquiring_session_reuses_cached_slot() {
        let m = manager(2);
        let now = Instant::now();
        let lease = m
            .acquire("chat-a", ConversationClass::InteractiveChat, now)
            .unwrap();
        let slot = lease.slot_index();
        lease.set_cached_tokens(4096).unwrap();
        lease.release_at(now);
        let resumed = m
            .acquire(
                "chat-a",
                ConversationClass::InteractiveChat,
                now + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(resumed.slot_index(), slot);
        assert_eq!(m.snapshot()[0].cached_tokens, 4096);
    }

    #[test]
    fn side_request_does_not_evict_recent_interactive_chat() {
        let m = manager(1);
        let now = Instant::now();
        let chat = m
            .acquire("chat", ConversationClass::InteractiveChat, now)
            .unwrap();
        chat.set_cached_tokens(2048).unwrap();
        chat.release_at(now);
        assert_eq!(
            m.acquire(
                "title",
                ConversationClass::SideRequest,
                now + Duration::from_secs(2)
            )
            .unwrap_err(),
            ConversationSlotError::NoEvictableSlot
        );
    }

    #[test]
    fn short_interactive_context_is_not_protected_from_side_requests() {
        let m = manager(1);
        let now = Instant::now();
        let chat = m
            .acquire("short-chat", ConversationClass::InteractiveChat, now)
            .unwrap();
        chat.set_cached_tokens(1024).unwrap();
        chat.release_at(now);
        let side = m
            .acquire(
                "title",
                ConversationClass::SideRequest,
                now + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(side.session_id(), "title");
    }

    #[test]
    fn side_request_can_reuse_expired_chat_slot() {
        let m = manager(1);
        let now = Instant::now();
        let chat = m
            .acquire("chat", ConversationClass::InteractiveChat, now)
            .unwrap();
        chat.set_cached_tokens(2048).unwrap();
        chat.release_at(now);
        let title = m
            .acquire(
                "title",
                ConversationClass::SideRequest,
                now + Duration::from_secs(601),
            )
            .unwrap();
        assert_eq!(title.session_id(), "title");
    }

    #[test]
    fn active_slots_are_never_evicted() {
        let m = manager(1);
        let _chat = m
            .acquire("chat", ConversationClass::InteractiveChat, Instant::now())
            .unwrap();
        assert_eq!(
            m.acquire("other", ConversationClass::AgentTask, Instant::now())
                .unwrap_err(),
            ConversationSlotError::NoEvictableSlot
        );
    }
}

