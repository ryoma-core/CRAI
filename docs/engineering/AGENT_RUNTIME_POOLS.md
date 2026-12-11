# Agent Runtime Pools

CRAI Agent roles can use a bounded pool of llama.cpp-compatible endpoints instead of one fixed endpoint.

## Configuration

Use either the persisted request field `crai_agent_runtime_urls` with a JSON array per role, or the role-specific environment variable below. Existing single-URL configuration remains supported.

| Role | Single endpoint | Endpoint pool |
|---|---|---|
| Architect | `CRAI_AGENT_ARCHITECT_URL` | `CRAI_AGENT_ARCHITECT_URLS` |
| Developer | `CRAI_AGENT_DEVELOPER_URL` | `CRAI_AGENT_DEVELOPER_URLS` |
| Reviewer | `CRAI_AGENT_REVIEWER_URL` | `CRAI_AGENT_REVIEWER_URLS` |
| Tester | `CRAI_AGENT_TESTER_URL` | `CRAI_AGENT_TESTER_URLS` |

Pool environment variables must contain a JSON array of HTTP(S) base URLs:

```powershell
$env:CRAI_AGENT_REVIEWER_URLS = '["http://127.0.0.1:8082","http://127.0.0.1:8084"]'
$env:CRAI_AGENT_TESTER_URLS = '["http://127.0.0.1:8083","http://127.0.0.1:8085"]'
```

Each candidate must expose `GET /v1/models` and `POST /v1/chat/completions`. Endpoint admission leases expire after 120 seconds and are renewed every 30 seconds while the Agent holds the permit; abandoned leases are reclaimed on the next admission attempt. If a role model is configured, every selected candidate must report that exact model ID. Reviewer and Tester remain fail-closed: they require a distinct isolated endpoint and verified model identity; they never silently fall back to the shared runtime.

## Selection and capacity

- At most four candidate URLs are considered per role.
- Duplicate URLs are removed after trimming trailing slashes. Invalid/non-HTTP(S) entries are ignored.
- Candidate `/v1/models` probes run concurrently with a five-second per-request timeout. An endpoint circuit opens after three consecutive unreachable, invalid, or non-successful `/v1/models` probes and is suppressed for 30 seconds; a responsive endpoint resets the transport-health failure streak even if its reported model does not match the requested model. If every candidate circuit is open, one configured candidate is still probed as a bounded recovery attempt.
- Healthy candidates are ordered by observed probe latency. The first candidate with an available in-flight permit is selected.
- `CRAI_AGENT_RUNTIME_POOL_CAPACITY` controls concurrent Agent requests per pooled endpoint. Valid range: 1 through 64. Default: 2. A JSON-array pool uses this limit even when only one valid endpoint remains; legacy single-URL settings retain their existing behavior.
- The selected endpoint's permit is held for the full Agent follow-up invocation. If every isolated candidate is unhealthy, has the wrong model, or is at capacity, Reviewer/Tester fail closed.
- Non-isolated roles may fall back to the shared runtime when no pool candidate is usable.

The circuit-breaker failure count and open-until timestamp are persisted in the Agent SQLite database, shared by backend processes, and pruned to at most 128 endpoint URLs. They survive backend restarts. When every circuit is open, a short SQLite lease allows only one backend process per endpoint to perform the recovery probe; a crashed probe releases itself after the lease TTL.

Each selected endpoint also receives an authoritative SQLite capacity lease. Lease acquisition uses an immediate write transaction, expires stale rows, counts current leases for the normalized endpoint URL, and inserts only when the configured global endpoint capacity is available. Renewal extends the lease every 30 seconds while the request is active; process termination leaves a bounded 120-second recovery window. If renewal cannot acquire the SQLite pool within 10 seconds, the row is missing, the lease has expired, or the update fails, the permit publishes a lost signal and the in-flight follow-up HTTP request is cancelled. A lost lease is never treated as a best-effort warning. The in-process semaphore is an additional fast gate, not the global capacity authority. Therefore endpoint capacity is shared across Backend processes that use the same Agent SQLite database. The local semaphore registry is bounded to 128 endpoint URLs per process.

These controls apply to Agent follow-up dispatch; they do not replace RuntimeManager's primary/failover lifecycle for the shared runtime.
