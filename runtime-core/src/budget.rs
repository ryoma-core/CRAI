use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BudgetKind {
    HostRam,
    DeviceVram,
    PinnedHostRam,
}
impl BudgetKind {
    const fn index(self) -> usize {
        match self {
            Self::HostRam => 0,
            Self::DeviceVram => 1,
            Self::PinnedHostRam => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BudgetSnapshot {
    pub host_ram_capacity_bytes: u64,
    pub host_ram_reserved_bytes: u64,
    pub device_vram_capacity_bytes: u64,
    pub device_vram_reserved_bytes: u64,
    pub pinned_host_ram_capacity_bytes: u64,
    pub pinned_host_ram_reserved_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BudgetError {
    CapacityExceeded {
        kind: BudgetKind,
        requested_bytes: u64,
        available_bytes: u64,
    },
    ArithmeticOverflow,
}
impl std::fmt::Display for BudgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CapacityExceeded { kind, requested_bytes, available_bytes } => write!(f, "{kind:?} budget exceeded: requested {requested_bytes} bytes, {available_bytes} available"),
            Self::ArithmeticOverflow => f.write_str("resource budget arithmetic overflow"),
        }
    }
}
impl std::error::Error for BudgetError {}

#[derive(Debug)]
struct State {
    capacity: [u64; 3],
    reserved: [u64; 3],
}

#[derive(Clone, Debug)]
pub struct ResourceBudget {
    state: Arc<Mutex<State>>,
}
impl ResourceBudget {
    pub fn new(host_ram_bytes: u64, device_vram_bytes: u64, pinned_host_ram_bytes: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                capacity: [host_ram_bytes, device_vram_bytes, pinned_host_ram_bytes],
                reserved: [0; 3],
            })),
        }
    }
    /// Atomically reserves bytes. The lease releases the reservation on drop.
    pub fn reserve(&self, kind: BudgetKind, bytes: u64) -> Result<BudgetLease, BudgetError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match kind {
            BudgetKind::HostRam | BudgetKind::DeviceVram => {
                let index = kind.index();
                let next = state.reserved[index]
                    .checked_add(bytes)
                    .ok_or(BudgetError::ArithmeticOverflow)?;
                let available = state.capacity[index].saturating_sub(state.reserved[index]);
                if next > state.capacity[index] {
                    return Err(BudgetError::CapacityExceeded {
                        kind,
                        requested_bytes: bytes,
                        available_bytes: available,
                    });
                }
                state.reserved[index] = next;
            }
            BudgetKind::PinnedHostRam => {
                let next_host = state.reserved[BudgetKind::HostRam.index()]
                    .checked_add(bytes)
                    .ok_or(BudgetError::ArithmeticOverflow)?;
                let host_available = state.capacity[BudgetKind::HostRam.index()]
                    .saturating_sub(state.reserved[BudgetKind::HostRam.index()]);
                if next_host > state.capacity[BudgetKind::HostRam.index()] {
                    return Err(BudgetError::CapacityExceeded {
                        kind: BudgetKind::HostRam,
                        requested_bytes: bytes,
                        available_bytes: host_available,
                    });
                }

                let pinned_index = BudgetKind::PinnedHostRam.index();
                let next_pinned = state.reserved[pinned_index]
                    .checked_add(bytes)
                    .ok_or(BudgetError::ArithmeticOverflow)?;
                let pinned_available = state.capacity[pinned_index]
                    .saturating_sub(state.reserved[pinned_index]);
                if next_pinned > state.capacity[pinned_index] {
                    return Err(BudgetError::CapacityExceeded {
                        kind: BudgetKind::PinnedHostRam,
                        requested_bytes: bytes,
                        available_bytes: pinned_available,
                    });
                }
                state.reserved[BudgetKind::HostRam.index()] = next_host;
                state.reserved[pinned_index] = next_pinned;
            }
        }
        Ok(BudgetLease {
            state: Arc::downgrade(&self.state),
            kind,
            bytes,
            active: true,
        })
    }
    pub fn snapshot(&self) -> BudgetSnapshot {
        let s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        BudgetSnapshot {
            host_ram_capacity_bytes: s.capacity[0],
            host_ram_reserved_bytes: s.reserved[0],
            device_vram_capacity_bytes: s.capacity[1],
            device_vram_reserved_bytes: s.reserved[1],
            pinned_host_ram_capacity_bytes: s.capacity[2],
            pinned_host_ram_reserved_bytes: s.reserved[2],
        }
    }
}

#[derive(Debug)]
pub struct BudgetLease {
    state: Weak<Mutex<State>>,
    kind: BudgetKind,
    bytes: u64,
    active: bool,
}
impl BudgetLease {
    pub fn kind(&self) -> BudgetKind {
        self.kind
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    pub fn release(mut self) {
        self.release_inner();
    }
    fn release_inner(&mut self) {
        if !self.active {
            return;
        }
        if let Some(state) = self.state.upgrade() {
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            let index = self.kind.index();
            s.reserved[index] = s.reserved[index].saturating_sub(self.bytes);
            if self.kind == BudgetKind::PinnedHostRam {
                let host_index = BudgetKind::HostRam.index();
                s.reserved[host_index] = s.reserved[host_index].saturating_sub(self.bytes);
            }
        }
        self.active = false;
    }
}
impl Drop for BudgetLease {
    fn drop(&mut self) {
        self.release_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservations_are_bounded_and_atomic() {
        let b = ResourceBudget::new(1024, 512, 128);
        let _lease = b.reserve(BudgetKind::HostRam, 768).unwrap();
        assert_eq!(
            b.reserve(BudgetKind::HostRam, 300).unwrap_err(),
            BudgetError::CapacityExceeded {
                kind: BudgetKind::HostRam,
                requested_bytes: 300,
                available_bytes: 256
            }
        );
        assert_eq!(b.snapshot().host_ram_reserved_bytes, 768);
    }
    #[test]
    fn drop_releases_reservation() {
        let b = ResourceBudget::new(1024, 512, 128);
        {
            let _lease = b.reserve(BudgetKind::DeviceVram, 400).unwrap();
        }
        assert_eq!(b.snapshot().device_vram_reserved_bytes, 0);
    }
    #[test]
    fn pinned_memory_is_also_charged_to_total_host_ram() {
        let b = ResourceBudget::new(100, 512, 200);
        let _pinned = b.reserve(BudgetKind::PinnedHostRam, 80).unwrap();
        assert_eq!(b.snapshot().host_ram_reserved_bytes, 80);
        assert_eq!(b.snapshot().pinned_host_ram_reserved_bytes, 80);
        assert_eq!(
            b.reserve(BudgetKind::HostRam, 30).unwrap_err(),
            BudgetError::CapacityExceeded {
                kind: BudgetKind::HostRam,
                requested_bytes: 30,
                available_bytes: 20,
            }
        );
    }

    #[test]
    fn pinned_reservation_checks_both_capacities_and_releases_both() {
        let b = ResourceBudget::new(1024, 512, 128);
        {
            let _pinned = b.reserve(BudgetKind::PinnedHostRam, 96).unwrap();
            assert_eq!(b.snapshot().host_ram_reserved_bytes, 96);
            assert_eq!(b.snapshot().pinned_host_ram_reserved_bytes, 96);
        }
        assert_eq!(b.snapshot().host_ram_reserved_bytes, 0);
        assert_eq!(b.snapshot().pinned_host_ram_reserved_bytes, 0);
        assert_eq!(
            b.reserve(BudgetKind::PinnedHostRam, 129).unwrap_err(),
            BudgetError::CapacityExceeded {
                kind: BudgetKind::PinnedHostRam,
                requested_bytes: 129,
                available_bytes: 128,
            }
        );
    }

    #[test]
    fn explicit_release_does_not_double_release_on_drop() {
        let b = ResourceBudget::new(1024, 512, 128);
        b.reserve(BudgetKind::PinnedHostRam, 64).unwrap().release();
        assert_eq!(b.snapshot().pinned_host_ram_reserved_bytes, 0);
    }
}
