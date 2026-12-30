use std::collections::{HashMap, HashSet};

/// Canonical MoE expert identity. Expert indices are local to a transformer layer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExpertId {
    pub layer_index: u32,
    pub expert_index: u32,
}
impl ExpertId {
    pub const fn new(layer_index: u32, expert_index: u32) -> Self {
        Self {
            layer_index,
            expert_index,
        }
    }
}

/// Deterministic MoE expert hot-set planner. This recommends residency; it does not allocate or pin memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertCacheConfig {
    pub capacity_bytes: u64,
    pub minimum_observations: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertAccessSnapshot {
    pub expert: ExpertId,
    pub bytes: u64,
    pub observations: u64,
    pub last_seen: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertPlacement {
    pub expert: ExpertId,
    pub bytes: u64,
    pub observations: u64,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertCachePlan {
    pub capacity_bytes: u64,
    pub selected_bytes: u64,
    pub placements: Vec<ExpertPlacement>,
    pub excluded_experts: usize,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpertCacheError {
    ZeroCapacity,
    ZeroExpertSize,
    DuplicateExpert(ExpertId),
    UnknownExpert(ExpertId),
    CounterExhausted,
}
impl std::fmt::Display for ExpertCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroCapacity => f.write_str("expert cache capacity must be non-zero"),
            Self::ZeroExpertSize => f.write_str("expert size must be non-zero"),
            Self::DuplicateExpert(id) => write!(
                f,
                "expert already registered: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
            Self::UnknownExpert(id) => write!(
                f,
                "unknown expert: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
            Self::CounterExhausted => f.write_str("expert access counter exhausted"),
        }
    }
}
impl std::error::Error for ExpertCacheError {}
#[derive(Clone, Debug)]
struct Record {
    bytes: u64,
    observations: u64,
    last_seen: u64,
}
#[derive(Clone, Debug)]
pub struct ExpertCachePlanner {
    config: ExpertCacheConfig,
    clock: u64,
    experts: HashMap<ExpertId, Record>,
}
impl ExpertCachePlanner {
    pub fn new(config: ExpertCacheConfig) -> Result<Self, ExpertCacheError> {
        if config.capacity_bytes == 0 {
            return Err(ExpertCacheError::ZeroCapacity);
        }
        Ok(Self {
            config,
            clock: 0,
            experts: HashMap::new(),
        })
    }
    pub fn register(&mut self, expert: ExpertId, bytes: u64) -> Result<(), ExpertCacheError> {
        if bytes == 0 {
            return Err(ExpertCacheError::ZeroExpertSize);
        }
        if self.experts.contains_key(&expert) {
            return Err(ExpertCacheError::DuplicateExpert(expert));
        }
        self.experts.insert(
            expert,
            Record {
                bytes,
                observations: 0,
                last_seen: 0,
            },
        );
        Ok(())
    }
    pub fn record_access(&mut self, expert: ExpertId) -> Result<(), ExpertCacheError> {
        let next = self
            .clock
            .checked_add(1)
            .ok_or(ExpertCacheError::CounterExhausted)?;
        let record = self
            .experts
            .get_mut(&expert)
            .ok_or(ExpertCacheError::UnknownExpert(expert))?;
        self.clock = next;
        record.observations = record.observations.saturating_add(1);
        record.last_seen = next;
        Ok(())
    }
    /// Applies a routing batch atomically without cloning the complete planner.
    /// All IDs and counter capacity are checked before any observation is changed.
    pub fn record_access_batch(&mut self, experts: &[ExpertId]) -> Result<(), ExpertCacheError> {
        let mut distinct = HashSet::with_capacity(experts.len());
        distinct.extend(experts.iter().copied());
        for expert in &distinct {
            if !self.experts.contains_key(expert) {
                return Err(ExpertCacheError::UnknownExpert(*expert));
            }
        }
        let count =
            u64::try_from(distinct.len()).map_err(|_| ExpertCacheError::CounterExhausted)?;
        let final_clock = self
            .clock
            .checked_add(count)
            .ok_or(ExpertCacheError::CounterExhausted)?;
        let mut next_clock = self.clock;
        for expert in distinct {
            next_clock += 1;
            let record = self.experts.get_mut(&expert).expect("batch IDs validated");
            record.observations = record.observations.saturating_add(1);
            record.last_seen = next_clock;
        }
        self.clock = final_clock;
        Ok(())
    }

    pub fn access_snapshot(&self) -> Vec<ExpertAccessSnapshot> {
        let mut values: Vec<_> = self
            .experts
            .iter()
            .map(|(&expert, r)| ExpertAccessSnapshot {
                expert,
                bytes: r.bytes,
                observations: r.observations,
                last_seen: r.last_seen,
            })
            .collect();
        values.sort_by_key(|v| v.expert);
        values
    }
    pub fn plan(&self) -> ExpertCachePlan {
        self.plan_excluding(&HashSet::new())
    }

    /// Excludes layer-scoped expert identities already resident in peer caches.
    pub fn plan_excluding(&self, peer_resident: &HashSet<ExpertId>) -> ExpertCachePlan {
        let mut candidates: Vec<_> = self
            .experts
            .iter()
            .filter(|(id, r)| {
                r.observations >= self.config.minimum_observations && !peer_resident.contains(*id)
            })
            .map(|(&id, r)| (id, r))
            .collect();
        candidates.sort_by(|(id_a, a), (id_b, b)| {
            b.observations
                .cmp(&a.observations)
                .then_with(|| b.last_seen.cmp(&a.last_seen))
                .then_with(|| id_a.cmp(id_b))
        });
        let mut selected_bytes = 0u64;
        let mut placements = Vec::new();
        for (expert, r) in candidates {
            if let Some(total) = selected_bytes.checked_add(r.bytes) {
                if total <= self.config.capacity_bytes {
                    selected_bytes = total;
                    placements.push(ExpertPlacement {
                        expert,
                        bytes: r.bytes,
                        observations: r.observations,
                    });
                }
            }
        }
        let excluded_experts = self.experts.len().saturating_sub(placements.len());
        ExpertCachePlan {
            capacity_bytes: self.config.capacity_bytes,
            selected_bytes,
            placements,
            excluded_experts,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn planner() -> ExpertCachePlanner {
        ExpertCachePlanner::new(ExpertCacheConfig {
            capacity_bytes: 100,
            minimum_observations: 1,
        })
        .unwrap()
    }
    #[test]
    fn selects_hot_experts_within_capacity() {
        let mut c = planner();
        let a = ExpertId::new(0, 1);
        let b = ExpertId::new(1, 1);
        let cold = ExpertId::new(2, 1);
        c.register(a, 60).unwrap();
        c.register(b, 40).unwrap();
        c.register(cold, 30).unwrap();
        for _ in 0..4 {
            c.record_access(b).unwrap();
        }
        for _ in 0..3 {
            c.record_access(a).unwrap();
        }
        c.record_access(cold).unwrap();
        let p = c.plan();
        assert_eq!(p.selected_bytes, 100);
        assert_eq!(
            p.placements.iter().map(|x| x.expert).collect::<Vec<_>>(),
            vec![b, a]
        );
        assert_eq!(p.excluded_experts, 1);
    }
    #[test]
    fn layer_scope_prevents_local_index_collisions() {
        let mut c = planner();
        let layer_zero = ExpertId::new(0, 7);
        let layer_one = ExpertId::new(1, 7);
        c.register(layer_zero, 40).unwrap();
        c.register(layer_one, 40).unwrap();
        c.record_access(layer_zero).unwrap();
        c.record_access(layer_one).unwrap();
        assert_eq!(c.access_snapshot().len(), 2);
        assert_ne!(c.access_snapshot()[0].expert, c.access_snapshot()[1].expert);
    }
    #[test]
    fn stable_identity_breaks_ties() {
        let mut c = planner();
        let later = ExpertId::new(1, 9);
        let earlier = ExpertId::new(0, 3);
        c.register(later, 40).unwrap();
        c.register(earlier, 40).unwrap();
        c.record_access(later).unwrap();
        c.record_access(earlier).unwrap();
        assert_eq!(c.plan().placements[0].expert, earlier);
    }
    #[test]
    fn threshold_excludes_cold_experts() {
        let mut c = ExpertCachePlanner::new(ExpertCacheConfig {
            capacity_bytes: 100,
            minimum_observations: 2,
        })
        .unwrap();
        let hot = ExpertId::new(0, 1);
        let cold = ExpertId::new(1, 1);
        c.register(hot, 10).unwrap();
        c.register(cold, 10).unwrap();
        c.record_access(hot).unwrap();
        c.record_access(hot).unwrap();
        c.record_access(cold).unwrap();
        assert_eq!(
            c.plan()
                .placements
                .iter()
                .map(|x| x.expert)
                .collect::<Vec<_>>(),
            vec![hot]
        );
    }
    #[test]
    fn peer_resident_experts_are_not_promoted_twice() {
        let mut c = planner();
        let a = ExpertId::new(0, 1);
        let b = ExpertId::new(1, 1);
        c.register(a, 40).unwrap();
        c.register(b, 40).unwrap();
        c.record_access(a).unwrap();
        c.record_access(b).unwrap();
        let peer = HashSet::from([a]);
        assert_eq!(
            c.plan_excluding(&peer)
                .placements
                .iter()
                .map(|x| x.expert)
                .collect::<Vec<_>>(),
            vec![b]
        );
    }
    #[test]
    fn unknown_expert_access_is_rejected() {
        assert_eq!(
            planner().record_access(ExpertId::new(3, 99)),
            Err(ExpertCacheError::UnknownExpert(ExpertId::new(3, 99)))
        );
    }
}
