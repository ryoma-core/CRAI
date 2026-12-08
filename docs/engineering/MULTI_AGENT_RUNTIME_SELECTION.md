# Multi-Agent Runtime Selection

Specialist runtime routing already has role-specific endpoint pools, model identity probes, circuit-breaker health, local semaphores, and cross-process SQLite capacity leases.

The selection policy now ranks healthy eligible endpoints by:

1. Lowest active cross-process lease count.
2. Lowest measured model identity probe latency.
3. Stable endpoint URL as a deterministic tie-breaker.

The selected endpoint must still pass the atomic capacity lease claim. The ranking is advisory because concurrent dispatches can change load between measurement and lease acquisition. Isolation-required roles continue to reject the shared primary runtime and require verified model identity. This increment does not yet implement historical specialist success scoring or retry-on-inference-failure; those remain separate work.
