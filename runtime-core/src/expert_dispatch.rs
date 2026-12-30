//! Model-independent bridge from backend Router selections to the Expert cache and
//! manifest-backed tensor reader. A backend adapter supplies layer-scoped Expert IDs;
//! this module does not inspect logits or infer model-specific routing semantics.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::expert_cache::{
    ExpertCacheConfig, ExpertCacheError, ExpertCachePlan, ExpertCachePlanner, ExpertId,
    ExpertPlacement,
};
use crate::expert_store::{ExpertWeightReader, ExpertWeightStoreError, MappedExpertTensor};

#[derive(Debug)]
pub enum ExpertDispatchError {
    Cache(ExpertCacheError),
    Store(ExpertWeightStoreError),
    Manifest(crate::expert_weights::ExpertWeightError),
    Poisoned,
    ExpertNotSelected(ExpertId),
}

impl std::fmt::Display for ExpertDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cache(error) => write!(f, "expert cache error: {error}"),
            Self::Store(error) => write!(f, "expert weight store error: {error}"),
            Self::Manifest(error) => write!(f, "expert manifest error: {error}"),
            Self::Poisoned => f.write_str("expert dispatch state lock is poisoned"),
            Self::ExpertNotSelected(id) => write!(
                f,
                "expert is not present in this dispatch plan: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
        }
    }
}

impl std::error::Error for ExpertDispatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cache(error) => Some(error),
            Self::Store(error) => Some(error),
            Self::Manifest(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ExpertCacheError> for ExpertDispatchError {
    fn from(value: ExpertCacheError) -> Self {
        Self::Cache(value)
    }
}

impl From<crate::expert_weights::ExpertWeightError> for ExpertDispatchError {
    fn from(value: crate::expert_weights::ExpertWeightError) -> Self {
        Self::Manifest(value)
    }
}

impl From<ExpertWeightStoreError> for ExpertDispatchError {
    fn from(value: ExpertWeightStoreError) -> Self {
        Self::Store(value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertDispatchSnapshot {
    pub observed_route_count: u64,
    pub distinct_experts: usize,
    pub latest_plan: ExpertCachePlan,
}

/// Opaque plan token. Its placements can be inspected but cannot be constructed
/// externally, so mapping is restricted to a plan produced by this coordinator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertDispatchPlan {
    inner: Arc<ExpertCachePlan>,
    routed_experts: Arc<HashSet<ExpertId>>,
}

impl ExpertDispatchPlan {
    pub fn capacity_bytes(&self) -> u64 {
        self.inner.capacity_bytes
    }

    pub fn selected_bytes(&self) -> u64 {
        self.inner.selected_bytes
    }

    pub fn placements(&self) -> &[ExpertPlacement] {
        &self.inner.placements
    }

    /// True when the Expert was selected for cache residency in this plan.
    pub fn contains(&self, expert: ExpertId) -> bool {
        self.inner
            .placements
            .iter()
            .any(|placement| placement.expert == expert)
    }

    /// True when the backend Router selected this Expert for the dispatch batch.
    /// Routed Experts remain executable from the file-backed tier even when cold.
    pub fn was_routed(&self, expert: ExpertId) -> bool {
        self.routed_experts.contains(&expert)
    }

    pub fn excluded_experts(&self) -> usize {
        self.inner.excluded_experts
    }
}

struct DispatchState {
    planner: ExpertCachePlanner,
    observed_route_count: u64,
    latest_plan: Arc<ExpertCachePlan>,
    latest_routed_experts: Arc<HashSet<ExpertId>>,
}

/// Connects actual backend-provided route decisions to residency planning and exact
/// file-backed tensor access. This is control-plane orchestration, not a model Router.
pub struct ExpertDispatchCoordinator {
    reader: Arc<ExpertWeightReader>,
    state: Mutex<DispatchState>,
}

impl std::fmt::Debug for ExpertDispatchCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExpertDispatchCoordinator")
            .field("model_path", &self.reader.path())
            .finish_non_exhaustive()
    }
}

impl ExpertDispatchCoordinator {
    /// Registers every Expert descriptor from the supplied verified manifest.
    /// Expert cache size is the sum of that Expert's validated tensor byte ranges.
    pub fn new(
        reader: Arc<ExpertWeightReader>,
        config: ExpertCacheConfig,
    ) -> Result<Self, ExpertDispatchError> {
        let mut planner = ExpertCachePlanner::new(config)?;
        for expert in reader.manifest().expert_ids() {
            let descriptor = reader.manifest().expert(expert)?;
            planner.register(expert, descriptor.total_bytes)?;
        }
        let latest_plan = Arc::new(planner.plan());
        Ok(Self {
            reader,
            state: Mutex::new(DispatchState {
                planner,
                observed_route_count: 0,
                latest_plan,
                latest_routed_experts: Arc::new(HashSet::new()),
            }),
        })
    }

    /// Records one routing decision batch. Repeated IDs within a batch count once,
    /// because a top-k route should contribute one observation per distinct Expert
    /// selected for that dispatch batch, not once per duplicate list entry.
    pub fn observe_routes(
        &self,
        routed_experts: &[ExpertId],
    ) -> Result<ExpertDispatchPlan, ExpertDispatchError> {
        let distinct: HashSet<_> = routed_experts.iter().copied().collect();
        // Validate the complete router batch before mutating planner observations.
        // A malformed batch must not leave a partially applied route update.
        for expert in &distinct {
            self.reader.manifest().expert(*expert)?;
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ExpertDispatchError::Poisoned)?;
        let next_route_count = state
            .observed_route_count
            .checked_add(1)
            .ok_or(ExpertCacheError::CounterExhausted)?;
        // The planner validates the complete batch and counter capacity before
        // mutating observations, avoiding a full HashMap clone on every route.
        let distinct: Vec<_> = distinct.into_iter().collect();
        state.planner.record_access_batch(&distinct)?;
        let next_plan = state.planner.plan();
        state.observed_route_count = next_route_count;
        state.latest_plan = Arc::new(next_plan);
        state.latest_routed_experts = Arc::new(distinct.into_iter().collect());
        Ok(ExpertDispatchPlan {
            inner: state.latest_plan.clone(),
            routed_experts: state.latest_routed_experts.clone(),
        })
    }

    /// Creates a new plan using the planner's current access observations.
    pub fn refresh_plan(&self) -> Result<ExpertDispatchPlan, ExpertDispatchError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ExpertDispatchError::Poisoned)?;
        state.latest_plan = Arc::new(state.planner.plan());
        Ok(ExpertDispatchPlan {
            inner: state.latest_plan.clone(),
            routed_experts: state.latest_routed_experts.clone(),
        })
    }

    /// Maps a tensor for an Expert selected by the backend Router in this dispatch
    /// batch. This path remains available even when the Expert is not in the hot cache.
    pub fn map_routed_tensor(
        &self,
        plan: &ExpertDispatchPlan,
        expert: ExpertId,
        tensor_name: &str,
    ) -> Result<MappedExpertTensor, ExpertDispatchError> {
        if !plan.was_routed(expert) {
            return Err(ExpertDispatchError::ExpertNotSelected(expert));
        }
        Ok(self.reader.map_tensor(expert, tensor_name)?)
    }

    /// Maps a tensor only when its Expert is selected for cache residency.
    /// Use map_routed_tensor for the active dispatch path.
    pub fn map_cached_tensor(
        &self,
        plan: &ExpertDispatchPlan,
        expert: ExpertId,
        tensor_name: &str,
    ) -> Result<MappedExpertTensor, ExpertDispatchError> {
        if !plan.contains(expert) {
            return Err(ExpertDispatchError::ExpertNotSelected(expert));
        }
        Ok(self.reader.map_tensor(expert, tensor_name)?)
    }

    /// Backward-compatible name for the cache-residency-gated mapping path.
    pub fn map_selected_tensor(
        &self,
        plan: &ExpertDispatchPlan,
        expert: ExpertId,
        tensor_name: &str,
    ) -> Result<MappedExpertTensor, ExpertDispatchError> {
        self.map_cached_tensor(plan, expert, tensor_name)
    }

    pub fn snapshot(&self) -> Result<ExpertDispatchSnapshot, ExpertDispatchError> {
        let state = self
            .state
            .lock()
            .map_err(|_| ExpertDispatchError::Poisoned)?;
        Ok(ExpertDispatchSnapshot {
            observed_route_count: state.observed_route_count,
            distinct_experts: state.planner.access_snapshot().len(),
            latest_plan: state.latest_plan.as_ref().clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expert_cache::ExpertCacheConfig;
    use crate::expert_store::ExpertWeightReader;
    use crate::expert_weights::{ExpertTensorRange, ExpertWeightManifest};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

    fn fixture() -> (PathBuf, Arc<ExpertWeightReader>, ExpertId, ExpertId) {
        let path = std::env::temp_dir().join(format!(
            "crazy-ai-dispatch-{}-{}.bin",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, b"abcdefghijklmnopqrstuvwxyz012345").unwrap();

        let hot = ExpertId::new(0, 3);
        let cold = ExpertId::new(1, 3);
        let mut manifest = ExpertWeightManifest::new(32).unwrap();
        manifest
            .register(
                hot,
                vec![ExpertTensorRange {
                    tensor_name: "layer0.expert3.weight".into(),
                    offset: 0,
                    byte_len: 12,
                }],
            )
            .unwrap();
        manifest
            .register(
                cold,
                vec![ExpertTensorRange {
                    tensor_name: "layer1.expert3.weight".into(),
                    offset: 16,
                    byte_len: 8,
                }],
            )
            .unwrap();
        let reader = Arc::new(ExpertWeightReader::open(&path, manifest).unwrap());
        (path, reader, hot, cold)
    }

    #[test]
    fn route_observations_promote_layer_scoped_experts() {
        let (path, reader, hot, cold) = fixture();
        let coordinator = ExpertDispatchCoordinator::new(
            reader,
            ExpertCacheConfig {
                capacity_bytes: 12,
                minimum_observations: 2,
            },
        )
        .unwrap();

        coordinator.observe_routes(&[hot, hot]).unwrap();
        let plan = coordinator.observe_routes(&[hot, cold]).unwrap();
        assert!(plan.contains(hot));
        assert!(!plan.contains(cold));
        assert_eq!(plan.selected_bytes(), 12);
        assert!(plan.was_routed(cold));
        assert!(!plan.contains(cold));
        // A cold Expert selected by the current Router batch remains readable from
        // the file-backed tier even though it is not promoted into the hot cache.
        let cold_tensor = coordinator
            .map_routed_tensor(&plan, cold, "layer1.expert3.weight")
            .unwrap();
        assert_eq!(cold_tensor.as_bytes(), b"qrstuvwx");
        drop(cold_tensor);
        assert_eq!(coordinator.snapshot().unwrap().observed_route_count, 2);
        coordinator.reader.release_file_mapping().unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn selected_expert_maps_exact_manifest_tensor() {
        let (path, reader, hot, cold) = fixture();
        let coordinator = ExpertDispatchCoordinator::new(
            reader,
            ExpertCacheConfig {
                capacity_bytes: 12,
                minimum_observations: 1,
            },
        )
        .unwrap();
        let plan = coordinator.observe_routes(&[hot]).unwrap();
        let tensor = coordinator
            .map_routed_tensor(&plan, hot, "layer0.expert3.weight")
            .unwrap();
        assert_eq!(tensor.as_bytes(), b"abcdefghijkl");
        assert!(plan.contains(hot));
        assert!(!plan.contains(cold));
        assert!(!plan.was_routed(cold));
        assert!(matches!(
            coordinator.map_routed_tensor(&plan, cold, "layer1.expert3.weight"),
            Err(ExpertDispatchError::ExpertNotSelected(id)) if id == cold
        ));
        drop(tensor);
        coordinator.reader.release_file_mapping().unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn unknown_router_expert_is_rejected_without_partial_plan_update() {
        let (path, reader, hot, _) = fixture();
        let coordinator = ExpertDispatchCoordinator::new(
            reader,
            ExpertCacheConfig {
                capacity_bytes: 12,
                minimum_observations: 1,
            },
        )
        .unwrap();
        let unknown = ExpertId::new(9, 9);
        assert!(matches!(
            coordinator.observe_routes(&[hot, unknown]),
            Err(ExpertDispatchError::Manifest(crate::expert_weights::ExpertWeightError::UnknownExpert(id))) if id == unknown
        ));
        assert_eq!(coordinator.snapshot().unwrap().observed_route_count, 0);
        coordinator.reader.release_file_mapping().unwrap();
        fs::remove_file(path).unwrap();
    }
}
