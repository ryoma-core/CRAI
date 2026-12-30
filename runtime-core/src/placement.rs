use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MemoryTier {
    DeviceVram,
    PinnedHostRam,
    HostRam,
    FileBacked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryPlacementConfig {
    pub host_ram_capacity_bytes: u64,
    pub host_ram_reserve_bytes: u64,
    pub pinned_host_capacity_bytes: u64,
    pub pinned_host_reserve_bytes: u64,
    pub device_vram_capacity_bytes: u64,
    pub device_vram_reserve_bytes: u64,
    pub file_backed_capacity_bytes: u64,
    pub allow_file_backed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacementRequest {
    pub resource_id: String,
    pub bytes: u64,
    pub priority: u8,
    pub preferred_tier: MemoryTier,
    pub fallback_tiers: Vec<MemoryTier>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlacementEntry {
    pub resource_id: String,
    pub bytes: u64,
    pub tier: MemoryTier,
    pub priority: u8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MemoryPlacementUsage {
    pub host_ram_bytes: u64,
    pub pinned_host_ram_bytes: u64,
    pub device_vram_bytes: u64,
    pub file_backed_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryPlacementPlan {
    pub placements: Vec<PlacementEntry>,
    pub usage: MemoryPlacementUsage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlacementError {
    InvalidResourceId,
    ZeroBytes(String),
    DuplicateResource(String),
    InvalidReserve,
    InsufficientCapacity(String),
    ArithmeticOverflow,
}
impl std::fmt::Display for PlacementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidResourceId => f.write_str("placement resource ID must not be empty"),
            Self::ZeroBytes(id) => write!(f, "placement resource has zero bytes: {id}"),
            Self::DuplicateResource(id) => write!(f, "duplicate placement resource: {id}"),
            Self::InvalidReserve => f.write_str("memory reserve exceeds tier capacity"),
            Self::InsufficientCapacity(id) => {
                write!(f, "no permitted memory tier can fit resource: {id}")
            }
            Self::ArithmeticOverflow => f.write_str("memory placement arithmetic overflow"),
        }
    }
}
impl std::error::Error for PlacementError {}

#[derive(Clone, Debug)]
pub struct MemoryPlacementPlanner {
    config: MemoryPlacementConfig,
}
impl MemoryPlacementPlanner {
    pub fn new(config: MemoryPlacementConfig) -> Result<Self, PlacementError> {
        if config.host_ram_reserve_bytes > config.host_ram_capacity_bytes
            || config.pinned_host_reserve_bytes > config.pinned_host_capacity_bytes
            || config.device_vram_reserve_bytes > config.device_vram_capacity_bytes
        {
            return Err(PlacementError::InvalidReserve);
        }
        Ok(Self { config })
    }

    /// Produces a deterministic plan only. It does not allocate, pin, copy, or evict memory.
    /// Pinned host bytes are also charged against total host RAM.
    pub fn plan(
        &self,
        requests: &[PlacementRequest],
    ) -> Result<MemoryPlacementPlan, PlacementError> {
        let mut ids = HashSet::with_capacity(requests.len());
        for request in requests {
            if request.resource_id.trim().is_empty() {
                return Err(PlacementError::InvalidResourceId);
            }
            if request.bytes == 0 {
                return Err(PlacementError::ZeroBytes(request.resource_id.clone()));
            }
            if !ids.insert(request.resource_id.as_str()) {
                return Err(PlacementError::DuplicateResource(
                    request.resource_id.clone(),
                ));
            }
        }

        let mut ordered: Vec<_> = requests.iter().collect();
        ordered.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.resource_id.cmp(&b.resource_id))
        });

        let mut usage = MemoryPlacementUsage::default();
        let mut placements = Vec::with_capacity(requests.len());
        for request in ordered {
            let mut tiers = Vec::with_capacity(request.fallback_tiers.len() + 2);
            tiers.push(request.preferred_tier);
            for tier in &request.fallback_tiers {
                if !tiers.contains(tier) {
                    tiers.push(*tier);
                }
            }
            if self.config.allow_file_backed && !tiers.contains(&MemoryTier::FileBacked) {
                tiers.push(MemoryTier::FileBacked);
            }

            let mut selected = None;
            for tier in tiers {
                if tier == MemoryTier::FileBacked && !self.config.allow_file_backed {
                    continue;
                }
                if self.can_fit(tier, request.bytes, usage) {
                    self.charge(tier, request.bytes, &mut usage)?;
                    selected = Some(tier);
                    break;
                }
            }
            let tier = selected
                .ok_or_else(|| PlacementError::InsufficientCapacity(request.resource_id.clone()))?;
            placements.push(PlacementEntry {
                resource_id: request.resource_id.clone(),
                bytes: request.bytes,
                tier,
                priority: request.priority,
            });
        }
        Ok(MemoryPlacementPlan { placements, usage })
    }

    fn can_fit(&self, tier: MemoryTier, bytes: u64, usage: MemoryPlacementUsage) -> bool {
        let available = match tier {
            MemoryTier::DeviceVram => self
                .config
                .device_vram_capacity_bytes
                .saturating_sub(self.config.device_vram_reserve_bytes)
                .saturating_sub(usage.device_vram_bytes),
            MemoryTier::PinnedHostRam => {
                let host = self
                    .config
                    .host_ram_capacity_bytes
                    .saturating_sub(self.config.host_ram_reserve_bytes)
                    .saturating_sub(usage.host_ram_bytes);
                let pinned = self
                    .config
                    .pinned_host_capacity_bytes
                    .saturating_sub(self.config.pinned_host_reserve_bytes)
                    .saturating_sub(usage.pinned_host_ram_bytes);
                host.min(pinned)
            }
            MemoryTier::HostRam => self
                .config
                .host_ram_capacity_bytes
                .saturating_sub(self.config.host_ram_reserve_bytes)
                .saturating_sub(usage.host_ram_bytes),
            MemoryTier::FileBacked => self
                .config
                .file_backed_capacity_bytes
                .saturating_sub(usage.file_backed_bytes),
        };
        bytes <= available
    }

    fn charge(
        &self,
        tier: MemoryTier,
        bytes: u64,
        usage: &mut MemoryPlacementUsage,
    ) -> Result<(), PlacementError> {
        let add = |value: &mut u64| -> Result<(), PlacementError> {
            *value = value
                .checked_add(bytes)
                .ok_or(PlacementError::ArithmeticOverflow)?;
            Ok(())
        };
        match tier {
            MemoryTier::DeviceVram => add(&mut usage.device_vram_bytes)?,
            MemoryTier::PinnedHostRam => {
                add(&mut usage.host_ram_bytes)?;
                add(&mut usage.pinned_host_ram_bytes)?;
            }
            MemoryTier::HostRam => add(&mut usage.host_ram_bytes)?,
            MemoryTier::FileBacked => add(&mut usage.file_backed_bytes)?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn planner() -> MemoryPlacementPlanner {
        MemoryPlacementPlanner::new(MemoryPlacementConfig {
            host_ram_capacity_bytes: 1000,
            host_ram_reserve_bytes: 200,
            pinned_host_capacity_bytes: 300,
            pinned_host_reserve_bytes: 50,
            device_vram_capacity_bytes: 500,
            device_vram_reserve_bytes: 100,
            file_backed_capacity_bytes: 5000,
            allow_file_backed: true,
        })
        .unwrap()
    }
    fn request(
        id: &str,
        bytes: u64,
        priority: u8,
        preferred: MemoryTier,
        fallback: Vec<MemoryTier>,
    ) -> PlacementRequest {
        PlacementRequest {
            resource_id: id.into(),
            bytes,
            priority,
            preferred_tier: preferred,
            fallback_tiers: fallback,
        }
    }

    #[test]
    fn pinned_host_placement_consumes_both_pinned_and_total_host_budgets() {
        let plan = planner()
            .plan(&[request(
                "experts",
                200,
                10,
                MemoryTier::PinnedHostRam,
                vec![],
            )])
            .unwrap();
        assert_eq!(plan.usage.host_ram_bytes, 200);
        assert_eq!(plan.usage.pinned_host_ram_bytes, 200);
    }

    #[test]
    fn high_priority_resources_are_placed_first() {
        let plan = planner()
            .plan(&[
                request(
                    "low",
                    450,
                    1,
                    MemoryTier::DeviceVram,
                    vec![MemoryTier::HostRam],
                ),
                request(
                    "high",
                    350,
                    9,
                    MemoryTier::DeviceVram,
                    vec![MemoryTier::HostRam],
                ),
            ])
            .unwrap();
        assert_eq!(plan.placements[0].resource_id, "high");
        assert_eq!(plan.placements[0].tier, MemoryTier::DeviceVram);
        assert_eq!(plan.placements[1].tier, MemoryTier::HostRam);
    }

    #[test]
    fn os_and_runtime_reserves_are_never_consumed() {
        let plan = planner()
            .plan(&[request(
                "gpu",
                401,
                1,
                MemoryTier::DeviceVram,
                vec![MemoryTier::FileBacked],
            )])
            .unwrap();
        assert_eq!(plan.placements[0].tier, MemoryTier::FileBacked);
        assert_eq!(plan.usage.device_vram_bytes, 0);
    }

    #[test]
    fn duplicate_resource_ids_are_rejected() {
        let item = request("same", 10, 1, MemoryTier::HostRam, vec![]);
        assert_eq!(
            planner().plan(&[item.clone(), item]).unwrap_err(),
            PlacementError::DuplicateResource("same".into())
        );
    }
}
