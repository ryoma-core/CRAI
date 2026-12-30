/// Iteration-level token budget planner for mixed prefill/decode work; not a tensor executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkPhase {
    Decode,
    Prefill,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchCandidate {
    pub request_id: String,
    pub phase: WorkPhase,
    pub remaining_tokens: usize,
    pub arrival_order: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BatchPlannerConfig {
    pub max_active_sequences: usize,
    pub reserved_prefill_sequences: usize,
    pub max_decode_tokens_per_iteration: usize,
    pub max_prefill_tokens_per_iteration: usize,
    pub max_prefill_chunk_tokens: usize,
}
impl Default for BatchPlannerConfig {
    fn default() -> Self {
        Self {
            max_active_sequences: 8,
            reserved_prefill_sequences: 1,
            max_decode_tokens_per_iteration: 8,
            max_prefill_tokens_per_iteration: 2048,
            max_prefill_chunk_tokens: 512,
        }
    }
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BatchAssignment {
    pub request_id: String,
    pub phase: WorkPhase,
    pub token_budget: usize,
}
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchPlan {
    pub assignments: Vec<BatchAssignment>,
    pub deferred_request_ids: Vec<String>,
    pub decode_tokens: usize,
    pub prefill_tokens: usize,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BatchPlannerError {
    InvalidConfiguration,
    InvalidCandidate,
    DuplicateRequestId,
}
impl std::fmt::Display for BatchPlannerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration => f.write_str("invalid batch planner configuration"),
            Self::InvalidCandidate => {
                f.write_str("candidate needs a non-empty ID and non-zero token count")
            }
            Self::DuplicateRequestId => f.write_str("duplicate request ID in batch candidates"),
        }
    }
}
impl std::error::Error for BatchPlannerError {}
#[derive(Clone, Debug)]
pub struct BatchPlanner {
    config: BatchPlannerConfig,
}
impl BatchPlanner {
    pub fn new(config: BatchPlannerConfig) -> Result<Self, BatchPlannerError> {
        if config.max_active_sequences == 0
            || config.reserved_prefill_sequences > config.max_active_sequences
            || config.max_decode_tokens_per_iteration == 0
            || config.max_prefill_tokens_per_iteration == 0
            || config.max_prefill_chunk_tokens == 0
        {
            return Err(BatchPlannerError::InvalidConfiguration);
        }
        Ok(Self { config })
    }
    pub const fn max_active_sequences(&self) -> usize {
        self.config.max_active_sequences
    }

    pub fn plan(&self, candidates: &[BatchCandidate]) -> Result<BatchPlan, BatchPlannerError> {
        let mut ids = std::collections::HashSet::with_capacity(candidates.len());
        for c in candidates {
            if c.request_id.trim().is_empty() || c.remaining_tokens == 0 {
                return Err(BatchPlannerError::InvalidCandidate);
            }
            if !ids.insert(c.request_id.as_str()) {
                return Err(BatchPlannerError::DuplicateRequestId);
            }
        }
        let mut ordered: Vec<_> = candidates.iter().collect();
        ordered.sort_by_key(|c| c.arrival_order);
        let mut plan = BatchPlan::default();
        let mut active = 0usize;
        let has_prefill = ordered.iter().any(|c| c.phase == WorkPhase::Prefill);
        let decode_sequence_limit = if has_prefill {
            self.config.max_active_sequences - self.config.reserved_prefill_sequences
        } else {
            self.config.max_active_sequences
        };
        for c in ordered.iter().filter(|c| c.phase == WorkPhase::Decode) {
            if active >= decode_sequence_limit
                || plan.decode_tokens >= self.config.max_decode_tokens_per_iteration
            {
                plan.deferred_request_ids.push(c.request_id.clone());
                continue;
            }
            plan.assignments.push(BatchAssignment {
                request_id: c.request_id.clone(),
                phase: WorkPhase::Decode,
                token_budget: 1,
            });
            plan.decode_tokens += 1;
            active += 1;
        }
        for c in ordered.iter().filter(|c| c.phase == WorkPhase::Prefill) {
            if active >= self.config.max_active_sequences
                || plan.prefill_tokens >= self.config.max_prefill_tokens_per_iteration
            {
                plan.deferred_request_ids.push(c.request_id.clone());
                continue;
            }
            let remaining = self.config.max_prefill_tokens_per_iteration - plan.prefill_tokens;
            let chunk = c
                .remaining_tokens
                .min(self.config.max_prefill_chunk_tokens)
                .min(remaining);
            if chunk == 0 {
                plan.deferred_request_ids.push(c.request_id.clone());
                continue;
            }
            plan.assignments.push(BatchAssignment {
                request_id: c.request_id.clone(),
                phase: WorkPhase::Prefill,
                token_budget: chunk,
            });
            plan.prefill_tokens += chunk;
            active += 1;
        }
        Ok(plan)
    }
}
impl Default for BatchPlanner {
    fn default() -> Self {
        Self::new(BatchPlannerConfig::default()).expect("default batch planner config is valid")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn planner() -> BatchPlanner {
        BatchPlanner::new(BatchPlannerConfig {
            max_active_sequences: 3,
            reserved_prefill_sequences: 1,
            max_decode_tokens_per_iteration: 2,
            max_prefill_tokens_per_iteration: 1000,
            max_prefill_chunk_tokens: 256,
        })
        .unwrap()
    }
    #[test]
    fn decode_is_admitted_before_prefill() {
        let c = vec![
            BatchCandidate {
                request_id: "p".into(),
                phase: WorkPhase::Prefill,
                remaining_tokens: 900,
                arrival_order: 0,
            },
            BatchCandidate {
                request_id: "d".into(),
                phase: WorkPhase::Decode,
                remaining_tokens: 1,
                arrival_order: 1,
            },
        ];
        let p = planner().plan(&c).unwrap();
        assert_eq!(p.assignments[0].phase, WorkPhase::Decode);
        assert_eq!(p.assignments[1].token_budget, 256);
    }
    #[test]
    fn prefill_chunks_are_bounded() {
        let c = (0..2)
            .map(|i| BatchCandidate {
                request_id: format!("p{i}"),
                phase: WorkPhase::Prefill,
                remaining_tokens: 900,
                arrival_order: i,
            })
            .collect::<Vec<_>>();
        let p = planner().plan(&c).unwrap();
        assert_eq!(p.prefill_tokens, 512);
        assert!(p.assignments.iter().all(|a| a.token_budget <= 256));
    }
    #[test]
    fn sequence_limit_defers_excess() {
        let c = (0..4)
            .map(|i| BatchCandidate {
                request_id: format!("d{i}"),
                phase: WorkPhase::Decode,
                remaining_tokens: 1,
                arrival_order: i,
            })
            .collect::<Vec<_>>();
        let p = planner().plan(&c).unwrap();
        assert_eq!(p.assignments.len(), 2);
        assert_eq!(p.deferred_request_ids, vec!["d2", "d3"]);
    }
    #[test]
    fn continuous_decode_does_not_consume_reserved_prefill_capacity() {
        let mut candidates = (0..4)
            .map(|i| BatchCandidate {
                request_id: format!("d{i}"),
                phase: WorkPhase::Decode,
                remaining_tokens: 1,
                arrival_order: i,
            })
            .collect::<Vec<_>>();
        candidates.push(BatchCandidate {
            request_id: "prefill".into(),
            phase: WorkPhase::Prefill,
            remaining_tokens: 600,
            arrival_order: 10,
        });
        let plan = planner().plan(&candidates).unwrap();
        assert_eq!(plan.decode_tokens, 2);
        assert_eq!(plan.prefill_tokens, 256);
        assert_eq!(plan.assignments.len(), 3);
    }

    #[test]
    fn active_decode_sequences_leave_reserved_capacity_for_prefill() {
        let candidates = vec![
            BatchCandidate {
                request_id: "decode-a".into(),
                phase: WorkPhase::Decode,
                remaining_tokens: 1,
                arrival_order: 0,
            },
            BatchCandidate {
                request_id: "decode-b".into(),
                phase: WorkPhase::Decode,
                remaining_tokens: 1,
                arrival_order: 1,
            },
            BatchCandidate {
                request_id: "prefill-a".into(),
                phase: WorkPhase::Prefill,
                remaining_tokens: 700,
                arrival_order: 2,
            },
            BatchCandidate {
                request_id: "prefill-b".into(),
                phase: WorkPhase::Prefill,
                remaining_tokens: 700,
                arrival_order: 3,
            },
        ];
        let plan = planner().plan(&candidates).unwrap();
        assert_eq!(plan.decode_tokens, 2);
        assert_eq!(plan.prefill_tokens, 256);
        assert_eq!(
            plan.assignments
                .iter()
                .filter(|assignment| assignment.phase == WorkPhase::Prefill)
                .count(),
            1
        );
        assert_eq!(plan.deferred_request_ids, vec!["prefill-b"]);
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let c = BatchCandidate {
            request_id: "same".into(),
            phase: WorkPhase::Decode,
            remaining_tokens: 1,
            arrival_order: 0,
        };
        assert_eq!(
            planner().plan(&[c.clone(), c]),
            Err(BatchPlannerError::DuplicateRequestId)
        );
    }
}
