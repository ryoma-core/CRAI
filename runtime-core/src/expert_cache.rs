use std::collections::{HashMap, HashSet};

/// Deterministic MoE expert hot-set planner. This recommends residency; it does not allocate or pin memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertCacheConfig { pub capacity_bytes: u64, pub minimum_observations: u64 }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertAccessSnapshot { pub expert_id: u32, pub bytes: u64, pub observations: u64, pub last_seen: u64 }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExpertPlacement { pub expert_id: u32, pub bytes: u64, pub observations: u64 }
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertCachePlan { pub capacity_bytes: u64, pub selected_bytes: u64, pub placements: Vec<ExpertPlacement>, pub excluded_experts: usize }
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpertCacheError { ZeroCapacity, ZeroExpertSize, DuplicateExpert(u32), UnknownExpert(u32), CounterExhausted }
impl std::fmt::Display for ExpertCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroCapacity => f.write_str("expert cache capacity must be non-zero"),
            Self::ZeroExpertSize => f.write_str("expert size must be non-zero"),
            Self::DuplicateExpert(id) => write!(f, "expert already registered: {id}"),
            Self::UnknownExpert(id) => write!(f, "unknown expert: {id}"),
            Self::CounterExhausted => f.write_str("expert access counter exhausted"),
        }
    }
}
impl std::error::Error for ExpertCacheError {}
#[derive(Clone, Debug)]
struct Record { bytes: u64, observations: u64, last_seen: u64 }
#[derive(Clone, Debug)]
pub struct ExpertCachePlanner { config: ExpertCacheConfig, clock: u64, experts: HashMap<u32, Record> }
impl ExpertCachePlanner {
    pub fn new(config: ExpertCacheConfig) -> Result<Self, ExpertCacheError> {
        if config.capacity_bytes == 0 { return Err(ExpertCacheError::ZeroCapacity); }
        Ok(Self { config, clock: 0, experts: HashMap::new() })
    }
    pub fn register(&mut self, id: u32, bytes: u64) -> Result<(), ExpertCacheError> {
        if bytes == 0 { return Err(ExpertCacheError::ZeroExpertSize); }
        if self.experts.contains_key(&id) { return Err(ExpertCacheError::DuplicateExpert(id)); }
        self.experts.insert(id, Record { bytes, observations: 0, last_seen: 0 });
        Ok(())
    }
    pub fn record_access(&mut self, id: u32) -> Result<(), ExpertCacheError> {
        let next = self.clock.checked_add(1).ok_or(ExpertCacheError::CounterExhausted)?;
        let record = self.experts.get_mut(&id).ok_or(ExpertCacheError::UnknownExpert(id))?;
        self.clock = next;
        record.observations = record.observations.saturating_add(1);
        record.last_seen = next;
        Ok(())
    }
    pub fn access_snapshot(&self) -> Vec<ExpertAccessSnapshot> {
        let mut values: Vec<_> = self.experts.iter().map(|(&expert_id, r)| ExpertAccessSnapshot {
            expert_id, bytes: r.bytes, observations: r.observations, last_seen: r.last_seen
        }).collect();
        values.sort_by_key(|v| v.expert_id);
        values
    }
    pub fn plan(&self) -> ExpertCachePlan {
        self.plan_excluding(&HashSet::new())
    }

    /// Excludes expert IDs already owned by peer caches, preventing duplicate residency.
    pub fn plan_excluding(&self, peer_resident: &HashSet<u32>) -> ExpertCachePlan {
        let mut candidates: Vec<_> = self.experts.iter()
            .filter(|(id, r)| r.observations >= self.config.minimum_observations && !peer_resident.contains(*id))
            .map(|(&id, r)| (id, r)).collect();
        candidates.sort_by(|(id_a, a), (id_b, b)| {
            b.observations.cmp(&a.observations).then_with(|| b.last_seen.cmp(&a.last_seen)).then_with(|| id_a.cmp(id_b))
        });
        let mut selected_bytes = 0u64;
        let mut placements = Vec::new();
        for (id, r) in candidates {
            if let Some(total) = selected_bytes.checked_add(r.bytes) {
                if total <= self.config.capacity_bytes {
                    selected_bytes = total;
                    placements.push(ExpertPlacement { expert_id: id, bytes: r.bytes, observations: r.observations });
                }
            }
        }
        let excluded_experts = self.experts.len().saturating_sub(placements.len());
        ExpertCachePlan { capacity_bytes: self.config.capacity_bytes, selected_bytes, placements, excluded_experts }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn planner() -> ExpertCachePlanner {
        ExpertCachePlanner::new(ExpertCacheConfig { capacity_bytes: 100, minimum_observations: 1 }).unwrap()
    }
    #[test]
    fn selects_hot_experts_within_capacity() {
        let mut c = planner(); c.register(1, 60).unwrap(); c.register(2, 40).unwrap(); c.register(3, 30).unwrap();
        for _ in 0..4 { c.record_access(2).unwrap(); } for _ in 0..3 { c.record_access(1).unwrap(); } c.record_access(3).unwrap();
        let p = c.plan(); assert_eq!(p.selected_bytes, 100);
        assert_eq!(p.placements.iter().map(|x| x.expert_id).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(p.excluded_experts, 1);
    }
    #[test]
    fn stable_id_breaks_ties() {
        let mut c = planner(); c.register(9, 40).unwrap(); c.register(3, 40).unwrap();
        c.record_access(9).unwrap(); c.record_access(3).unwrap();
        assert_eq!(c.plan().placements[0].expert_id, 3);
    }
    #[test]
    fn threshold_excludes_cold_experts() {
        let mut c = ExpertCachePlanner::new(ExpertCacheConfig { capacity_bytes: 100, minimum_observations: 2 }).unwrap();
        c.register(1, 10).unwrap(); c.register(2, 10).unwrap();
        c.record_access(1).unwrap(); c.record_access(1).unwrap(); c.record_access(2).unwrap();
        assert_eq!(c.plan().placements.iter().map(|x| x.expert_id).collect::<Vec<_>>(), vec![1]);
    }
    #[test]
    fn peer_resident_experts_are_not_promoted_twice() {
        let mut c = planner();
        c.register(1, 40).unwrap();
        c.register(2, 40).unwrap();
        c.record_access(1).unwrap();
        c.record_access(2).unwrap();
        let peer = HashSet::from([1]);
        let plan = c.plan_excluding(&peer);
        assert_eq!(plan.placements.iter().map(|x| x.expert_id).collect::<Vec<_>>(), vec![2]);
    }

    #[test]
    fn unknown_expert_access_is_rejected() {
        assert_eq!(planner().record_access(99), Err(ExpertCacheError::UnknownExpert(99)));
    }
}
