use crate::backend::{BackendCapabilities, BackendKind};

/// Capabilities a caller requires before a model is admitted to a backend.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BackendCapabilityRequirements {
    pub native_execution: bool,
    pub streaming: bool,
    pub cancellation: bool,
    pub continuous_batching: bool,
    pub paged_kv_cache: bool,
    pub prefix_cache: bool,
    pub kv_cache_telemetry: bool,
    pub cpu_offload: bool,
    pub gpu_offload: bool,
    pub speculative_decoding: bool,
    pub batched_speculative_decoding: bool,
    pub structured_output: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BackendCapabilityError {
    pub backend: BackendKind,
    pub missing: Vec<&'static str>,
}

impl std::fmt::Display for BackendCapabilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "backend {:?} does not satisfy required capabilities: {}",
            self.backend,
            self.missing.join(", ")
        )
    }
}

impl std::error::Error for BackendCapabilityError {}

impl BackendCapabilityRequirements {
    /// Validates declared capabilities before model load/adoption. This checks
    /// adapter claims only; concrete backend probes must still verify runtime support.
    pub fn validate(
        self,
        backend: BackendKind,
        actual: BackendCapabilities,
    ) -> Result<(), BackendCapabilityError> {
        let mut missing = Vec::new();
        if self.native_execution && backend != BackendKind::Native {
            missing.push("native_execution");
        }
        macro_rules! require {
            ($field:ident) => {
                if self.$field && !actual.$field {
                    missing.push(stringify!($field));
                }
            };
        }
        require!(streaming);
        require!(cancellation);
        require!(continuous_batching);
        require!(paged_kv_cache);
        require!(prefix_cache);
        require!(kv_cache_telemetry);
        require!(cpu_offload);
        require!(gpu_offload);
        require!(speculative_decoding);
        require!(batched_speculative_decoding);
        require!(structured_output);

        if missing.is_empty() {
            Ok(())
        } else {
            Err(BackendCapabilityError { backend, missing })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_http_adapter_for_http_compatible_requirements() {
        let requirements = BackendCapabilityRequirements {
            streaming: true,
            cancellation: true,
            prefix_cache: true,
            ..Default::default()
        };
        let capabilities = BackendCapabilities {
            streaming: true,
            cancellation: true,
            prefix_cache: true,
            ..Default::default()
        };
        assert!(requirements
            .validate(BackendKind::LlamaCpp, capabilities)
            .is_ok());
    }

    #[test]
    fn rejects_http_adapter_when_native_execution_is_required() {
        let requirements = BackendCapabilityRequirements {
            native_execution: true,
            ..Default::default()
        };
        let error = requirements
            .validate(BackendKind::LlamaCpp, BackendCapabilities::default())
            .unwrap_err();
        assert_eq!(error.missing, vec!["native_execution"]);
    }

    #[test]
    fn reports_all_missing_capabilities_in_stable_order() {
        let requirements = BackendCapabilityRequirements {
            native_execution: true,
            streaming: true,
            cancellation: true,
            gpu_offload: true,
            ..Default::default()
        };
        let error = requirements
            .validate(BackendKind::LlamaCpp, BackendCapabilities::default())
            .unwrap_err();
        assert_eq!(
            error.missing,
            vec![
                "native_execution",
                "streaming",
                "cancellation",
                "gpu_offload"
            ]
        );
    }

    #[test]
    fn accepts_native_backend_when_declared_capabilities_match() {
        let requirements = BackendCapabilityRequirements {
            native_execution: true,
            streaming: true,
            cancellation: true,
            gpu_offload: true,
            ..Default::default()
        };
        let capabilities = BackendCapabilities {
            streaming: true,
            cancellation: true,
            gpu_offload: true,
            ..Default::default()
        };
        assert!(requirements
            .validate(BackendKind::Native, capabilities)
            .is_ok());
    }
}
