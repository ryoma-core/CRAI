use std::{
    any::Any,
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferDirection {
    HostToDevice,
    DeviceToHost,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TransferId(u64);
impl TransferId {
    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferConfig {
    pub max_in_flight_transfers: usize,
    pub max_in_flight_bytes: u64,
}
impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            max_in_flight_transfers: 8,
            max_in_flight_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TransferSnapshot {
    pub active_transfers: usize,
    pub submitted_transfers: usize,
    pub detached_submitted_transfers: usize,
    pub in_flight_bytes: u64,
    pub host_to_device_bytes: u64,
    pub device_to_host_bytes: u64,
    pub accepting_submissions: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransferError {
    InvalidConfiguration,
    ZeroBytes,
    CapacityExceeded {
        requested_bytes: u64,
        available_bytes: u64,
    },
    TransferLimitReached {
        capacity: usize,
    },
    IdExhausted,
    UnknownTransfer(TransferId),
    AlreadySubmitted(TransferId),
    NotSubmitted(TransferId),
    ShuttingDown,
    ShutdownTimeout {
        active_transfers: usize,
    },
}
impl std::fmt::Display for TransferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid transfer coordinator configuration"),
            Self::ZeroBytes => f.write_str("transfer size must be non-zero"),
            Self::CapacityExceeded { requested_bytes, available_bytes } => write!(f, "transfer buffer budget exceeded: requested {requested_bytes}, {available_bytes} available"),
            Self::TransferLimitReached { capacity } => write!(f, "in-flight transfer limit reached ({capacity})"),
            Self::IdExhausted => f.write_str("transfer ID counter exhausted"),
            Self::UnknownTransfer(id) => write!(f, "unknown transfer {}", id.0),
            Self::AlreadySubmitted(id) => write!(f, "transfer {} was already submitted", id.0),
            Self::NotSubmitted(id) => write!(f, "transfer {} has not been submitted", id.0),
            Self::ShuttingDown => f.write_str("transfer coordinator is shutting down and rejects new submissions"),
            Self::ShutdownTimeout { active_transfers } => write!(f, "transfer coordinator shutdown timed out with {active_transfers} active transfers"),
        }
    }
}
impl std::error::Error for TransferError {}

struct TransferRecord {
    direction: TransferDirection,
    bytes: u64,
    submitted: bool,
    detached: bool,
    // Retains staging/pinned-buffer ownership until completion is confirmed.
    _resource: Arc<dyn Any + Send + Sync>,
    // Self-keepalive: if every external coordinator owner disappears while DMA
    // is submitted, preserve State and its resources rather than freeing them.
    // Removing the record on completion breaks this intentional cycle.
    _keepalive: Arc<Mutex<State>>,
}
#[derive(Default)]
struct State {
    next_id: u64,
    in_flight_bytes: u64,
    records: HashMap<TransferId, TransferRecord>,
    accepting_submissions: bool,
}
#[derive(Clone)]
pub struct TransferCoordinator {
    config: TransferConfig,
    state: Arc<Mutex<State>>,
    drained: Arc<Condvar>,
}
impl std::fmt::Debug for TransferCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferCoordinator")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl TransferCoordinator {
    pub fn new(config: TransferConfig) -> Result<Self, TransferError> {
        if config.max_in_flight_transfers == 0 || config.max_in_flight_bytes == 0 {
            return Err(TransferError::InvalidConfiguration);
        }
        Ok(Self {
            config,
            state: Arc::new(Mutex::new(State {
                next_id: 1,
                accepting_submissions: true,
                ..State::default()
            })),
            drained: Arc::new(Condvar::new()),
        })
    }

    /// Reserves bounded transfer capacity and retains the resource until the GPU/IO event completes.
    pub fn begin<T: Any + Send + Sync>(
        &self,
        direction: TransferDirection,
        bytes: u64,
        resource: Arc<T>,
    ) -> Result<TransferLease, TransferError> {
        if bytes == 0 {
            return Err(TransferError::ZeroBytes);
        }
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.accepting_submissions {
            return Err(TransferError::ShuttingDown);
        }
        if state.records.len() >= self.config.max_in_flight_transfers {
            return Err(TransferError::TransferLimitReached {
                capacity: self.config.max_in_flight_transfers,
            });
        }
        let next_bytes =
            state
                .in_flight_bytes
                .checked_add(bytes)
                .ok_or(TransferError::CapacityExceeded {
                    requested_bytes: bytes,
                    available_bytes: self
                        .config
                        .max_in_flight_bytes
                        .saturating_sub(state.in_flight_bytes),
                })?;
        if next_bytes > self.config.max_in_flight_bytes {
            return Err(TransferError::CapacityExceeded {
                requested_bytes: bytes,
                available_bytes: self
                    .config
                    .max_in_flight_bytes
                    .saturating_sub(state.in_flight_bytes),
            });
        }
        if state.next_id == 0 {
            return Err(TransferError::IdExhausted);
        }
        let raw_id = state.next_id;
        state.next_id = raw_id.checked_add(1).unwrap_or(0);
        let id = TransferId(raw_id);
        let resource: Arc<dyn Any + Send + Sync> = resource;
        state.records.insert(
            id,
            TransferRecord {
                direction,
                bytes,
                submitted: false,
                detached: false,
                _resource: resource,
                _keepalive: self.state.clone(),
            },
        );
        state.in_flight_bytes = next_bytes;
        Ok(TransferLease {
            coordinator: self.clone(),
            id,
            active: true,
        })
    }

    pub fn complete(&self, id: TransferId) -> Result<(), TransferError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let record = state
            .records
            .get(&id)
            .ok_or(TransferError::UnknownTransfer(id))?;
        if !record.submitted {
            return Err(TransferError::NotSubmitted(id));
        }
        let record = state.records.remove(&id).expect("record checked above");
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(record.bytes);
        self.drained.notify_all();
        Ok(())
    }

    /// Completes a submitted record if it is still present. This is useful
    /// when a shutdown drainer races with a request-side event poller.
    pub fn complete_if_present(&self, id: TransferId) -> Result<bool, TransferError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let Some(record) = state.records.get(&id) else {
            return Ok(false);
        };
        if !record.submitted {
            return Err(TransferError::NotSubmitted(id));
        }
        let record = state.records.remove(&id).expect("record checked above");
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(record.bytes);
        self.drained.notify_all();
        Ok(true)
    }

    /// Closes admission atomically. Submitted records remain owned until their
    /// backend completion event is reconciled by the event watcher.
    pub fn begin_shutdown(&self) -> TransferSnapshot {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.accepting_submissions = false;
        self.drained.notify_all();
        snapshot_state(&state)
    }

    /// Waits for all transfer records, including detached submissions, to be
    /// completed. This barrier does not itself synchronize a GPU or backend.
    pub fn wait_until_drained(&self, timeout: Duration) -> Result<(), TransferError> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (state, _wait) = self
            .drained
            .wait_timeout_while(state, timeout, |s| !s.records.is_empty())
            .unwrap_or_else(|p| p.into_inner());
        if !state.records.is_empty() {
            return Err(TransferError::ShutdownTimeout {
                active_transfers: state.records.len(),
            });
        }
        Ok(())
    }

    pub fn is_accepting_submissions(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accepting_submissions
    }

    pub fn snapshot(&self) -> TransferSnapshot {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        snapshot_state(&state)
    }

    /// Returns retained resources for submitted records of one concrete type.
    /// The returned Arcs keep each resource alive while a backend drains it.
    pub fn submitted_resources<T: Any + Send + Sync>(&self) -> Vec<(TransferId, Arc<T>)> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state
            .records
            .iter()
            .filter_map(|(id, record)| {
                if !record.submitted {
                    return None;
                }
                Arc::downcast::<T>(record._resource.clone())
                    .ok()
                    .map(|resource| (*id, resource))
            })
            .collect()
    }

    pub fn contains(&self, id: TransferId) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .records
            .contains_key(&id)
    }
}

fn snapshot_state(state: &State) -> TransferSnapshot {
    let mut snapshot = TransferSnapshot {
        active_transfers: state.records.len(),
        in_flight_bytes: state.in_flight_bytes,
        accepting_submissions: state.accepting_submissions,
        ..TransferSnapshot::default()
    };
    for record in state.records.values() {
        if record.submitted {
            snapshot.submitted_transfers += 1;
            if record.detached {
                snapshot.detached_submitted_transfers += 1;
            }
        }
        match record.direction {
            TransferDirection::HostToDevice => {
                snapshot.host_to_device_bytes =
                    snapshot.host_to_device_bytes.saturating_add(record.bytes)
            }
            TransferDirection::DeviceToHost => {
                snapshot.device_to_host_bytes =
                    snapshot.device_to_host_bytes.saturating_add(record.bytes)
            }
        }
    }
    snapshot
}

pub struct TransferLease {
    coordinator: TransferCoordinator,
    id: TransferId,
    active: bool,
}
impl std::fmt::Debug for TransferLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferLease")
            .field("id", &self.id)
            .field("active", &self.active)
            .finish()
    }
}
impl TransferLease {
    pub fn id(&self) -> TransferId {
        self.id
    }

    pub fn is_active(&self) -> bool {
        self.coordinator.contains(self.id)
    }

    pub fn mark_submitted(&self) -> Result<(), TransferError> {
        let mut state = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !state.accepting_submissions {
            return Err(TransferError::ShuttingDown);
        }
        let record = state
            .records
            .get_mut(&self.id)
            .ok_or(TransferError::UnknownTransfer(self.id))?;
        if record.submitted {
            return Err(TransferError::AlreadySubmitted(self.id));
        }
        record.submitted = true;
        Ok(())
    }

    /// Call only after the backend completion event confirms the transfer has stopped reading the resource.
    pub fn complete(mut self) -> Result<(), TransferError> {
        self.coordinator.complete_if_present(self.id)?;
        self.active = false;
        Ok(())
    }

    /// Call only after the backend confirms a submitted transfer was cancelled or drained.
    pub fn abort_after_drain(mut self) -> Result<(), TransferError> {
        self.coordinator.complete_if_present(self.id)?;
        self.active = false;
        Ok(())
    }
}
impl Drop for TransferLease {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self
            .coordinator
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let release = state
            .records
            .get(&self.id)
            .map(|record| !record.submitted)
            .unwrap_or(false);
        if release {
            if let Some(record) = state.records.remove(&self.id) {
                state.in_flight_bytes = state.in_flight_bytes.saturating_sub(record.bytes);
                self.coordinator.drained.notify_all();
            }
        } else if let Some(record) = state.records.get_mut(&self.id) {
            record.detached = true;
        }
        // Submitted records deliberately remain owned by the coordinator until complete(id).
    }
}

impl Default for TransferCoordinator {
    fn default() -> Self {
        Self::new(TransferConfig::default()).expect("default transfer config is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_resources_survive_loss_of_all_but_one_coordinator_owner() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let coordinator = TransferCoordinator::default();
        let watcher = coordinator.clone();
        let lease = coordinator
            .begin(
                TransferDirection::HostToDevice,
                8,
                Arc::new(DropCounter(drops.clone())),
            )
            .unwrap();
        let id = lease.id();
        lease.mark_submitted().unwrap();
        drop(lease);
        drop(coordinator);

        assert_eq!(drops.load(Ordering::SeqCst), 0);
        watcher.complete(id).unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn shutdown_closes_admission_and_waits_for_detached_submissions() {
        use std::time::Duration;

        let c = TransferCoordinator::default();
        let lease = c
            .begin(TransferDirection::HostToDevice, 16, Arc::new(vec![0u8; 16]))
            .unwrap();
        let id = lease.id();
        lease.mark_submitted().unwrap();
        drop(lease);

        let snapshot = c.begin_shutdown();
        assert!(!snapshot.accepting_submissions);
        assert_eq!(snapshot.detached_submitted_transfers, 1);
        assert_eq!(
            c.begin(TransferDirection::HostToDevice, 8, Arc::new(vec![0u8; 8]))
                .unwrap_err(),
            TransferError::ShuttingDown
        );
        assert_eq!(
            c.wait_until_drained(Duration::from_millis(1)),
            Err(TransferError::ShutdownTimeout {
                active_transfers: 1
            })
        );

        c.complete(id).unwrap();
        assert_eq!(c.wait_until_drained(Duration::from_millis(10)), Ok(()));
        assert_eq!(c.snapshot().active_transfers, 0);
    }

    #[test]
    fn shutdown_race_rejects_unsubmitted_lease_promotion() {
        let c = TransferCoordinator::default();
        let lease = c
            .begin(TransferDirection::HostToDevice, 8, Arc::new(vec![0u8; 8]))
            .unwrap();
        c.begin_shutdown();
        assert_eq!(lease.mark_submitted(), Err(TransferError::ShuttingDown));
        drop(lease);
        assert_eq!(c.snapshot().active_transfers, 0);
    }

    #[test]
    fn capacity_is_bounded() {
        let c = TransferCoordinator::new(TransferConfig {
            max_in_flight_transfers: 1,
            max_in_flight_bytes: 64,
        })
        .unwrap();
        let _lease = c
            .begin(TransferDirection::HostToDevice, 48, Arc::new(vec![0u8; 48]))
            .unwrap();
        assert_eq!(
            c.begin(TransferDirection::HostToDevice, 32, Arc::new(vec![0u8; 32]))
                .unwrap_err(),
            TransferError::TransferLimitReached { capacity: 1 }
        );
    }

    #[test]
    fn dropping_unsubmitted_transfer_releases_reservation() {
        let c = TransferCoordinator::new(TransferConfig {
            max_in_flight_transfers: 2,
            max_in_flight_bytes: 64,
        })
        .unwrap();
        {
            let _lease = c
                .begin(TransferDirection::DeviceToHost, 32, Arc::new(vec![0u8; 32]))
                .unwrap();
        }
        assert_eq!(c.snapshot().in_flight_bytes, 0);
    }

    #[test]
    fn submitted_resource_stays_owned_until_completion() {
        let c = TransferCoordinator::new(TransferConfig {
            max_in_flight_transfers: 2,
            max_in_flight_bytes: 64,
        })
        .unwrap();
        let lease = c
            .begin(TransferDirection::HostToDevice, 48, Arc::new(vec![7u8; 48]))
            .unwrap();
        let id = lease.id();
        lease.mark_submitted().unwrap();
        drop(lease);
        assert_eq!(c.snapshot().in_flight_bytes, 48);
        assert_eq!(c.snapshot().submitted_transfers, 1);
        assert_eq!(c.snapshot().detached_submitted_transfers, 1);
        c.complete(id).unwrap();
        assert_eq!(c.snapshot().in_flight_bytes, 0);
    }

    #[test]
    fn lease_completion_is_idempotent_after_shutdown_reconciliation() {
        let c = TransferCoordinator::default();
        let lease = c
            .begin(TransferDirection::HostToDevice, 8, Arc::new(vec![0u8; 8]))
            .unwrap();
        let id = lease.id();
        lease.mark_submitted().unwrap();
        assert!(c.complete_if_present(id).unwrap());
        assert!(!c.complete_if_present(id).unwrap());
        lease.complete().unwrap();
        assert_eq!(c.snapshot().active_transfers, 0);
    }

    #[test]
    fn completion_before_submission_is_rejected() {
        let c = TransferCoordinator::new(TransferConfig::default()).unwrap();
        let lease = c
            .begin(TransferDirection::HostToDevice, 8, Arc::new(vec![0u8; 8]))
            .unwrap();
        assert_eq!(
            c.complete(lease.id()),
            Err(TransferError::NotSubmitted(lease.id()))
        );
    }
}

