# WorkingSetManager Implementation

Status: First bounded request-arena and spill-store implementation is present in `runtime-core`. Context cache, startup scavenging, ACL enforcement, and OS telemetry are not implemented yet.

## Runtime model

`WorkingSetManager` is a shared coordinator instance. Each `begin_request()` creates a `RequestWorkingSet` with an independent lifetime.

- Request-owned buffers are released when the request is dropped or explicitly finished.
- `store_vec` transfers an owned `Vec<u8>` into the RAM tier without another payload copy; borrowed `store_bytes` copies only after a RAM reservation succeeds.
- Admission is bounded by active request count and buffer count.
- Every buffer has a maximum size.
- The manager enforces both per-request and manager-wide RAM reservations.
- RAM is preferred. If the RAM quota is exhausted, a configured spill directory may be used.
- Spill bytes have both per-request and process-wide quotas.
- `copy_to` streams a buffer to a caller-provided writer. It does not create a second full-size in-memory copy.
- A spill file is deleted during request teardown. If deletion fails, its bytes remain charged to the process spill quota and are reported as orphaned bytes.

## Windows virtual memory and Pagefile

The in-memory tier uses ordinary Rust allocations. Windows manages their virtual-memory residency and paging policy, including Pagefile use when applicable. CRAI does not open, map, size, or write `pagefile.sys`, and does not assume that every evicted page will be written to disk.

Pagefile is therefore an OS-managed safety net, not a CRAI-controlled spill tier. CRAI first enforces its own RAM quotas and uses explicit spill files for payloads that should not remain in the active heap.

## Configuration

`WorkingSetConfig` defines:

- `max_active_requests`
- `max_buffers_per_request`
- `max_buffer_bytes`
- `max_request_memory_bytes` and `max_total_memory_bytes`
- `max_request_spill_bytes` and `max_total_spill_bytes`
- optional `spill_directory`

Spill is disabled unless a directory is explicitly configured. Configure a dedicated CRAI temporary directory under a user-private location. The current implementation does not set or verify Windows ACLs; ACL hardening must be completed before storing sensitive evidence in spill files.

## Important boundaries

- This is a request-scoped arena and spill fallback, not yet the full proposed WorkingSetManager.
- LRU/TTL cross-request ContextCache with lease-aware eviction is not implemented.
- ContextAssembler and token-budget-aware evidence selection are not implemented.
- Startup crash scavenging is not implemented. A process crash can leave spill files behind; cleanup must be limited to a dedicated CRAI temp root and validated by ownership/age.
- No secure-erasure guarantee is made. Pagefile, filesystem journaling, SSD remapping, and other copies may retain remnants.
- Spill files contain raw bytes supplied by the caller. Callers must redact or encrypt sensitive evidence before storing it.
- The module's counters track CRAI reservations, not actual resident physical pages, committed process memory, or Windows working-set size.
- No direct Pagefile configuration or OS paging telemetry is performed.

## Integration sequence

1. Integrate request arena ownership into RuntimeCore request execution.
2. Add lease-aware bounded LRU/TTL ContextCache.
3. Add streaming ContextAssembler with source IDs and token/byte budgets.
4. Add Windows-private temp-root ACL validation and startup stale-file scavenging.
5. Connect Windows process memory / page-fault observations without conflating virtual bytes, committed bytes, and resident working-set bytes.
6. Add adversarial lifecycle tests and Windows-specific cleanup validation before enabling Agent integration.
