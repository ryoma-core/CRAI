# On-demand Knowledge Acquisition

## Current implementation status

The initial acquisition path is implemented as isolated Agent-database functionality:

- `POST /api/knowledge/acquisition/requests` creates a durable research request.
- `GET /api/knowledge/acquisition/requests` lists recent request state.
- `GET /api/knowledge/acquisition/requests/{request_id}/candidates` lists persisted search candidates for a request.
- `POST /api/knowledge/acquisition/search-sources` searches a configured SearXNG `/search` JSON endpoint. Configure it with `CRAI_SEARCH_ENDPOINT`. If it is absent, CRAI returns an explicit `503` configuration error rather than fabricating results.
- `GET /api/knowledge/acquisition/sources` lists archived sources and version counts.
- `GET /api/knowledge/acquisition/sources/{source_id}/versions` lists immutable versions and their extraction artifact counts.
- `POST /api/knowledge/acquisition/sources/{source_id}/refresh` re-fetches the canonical URL. An identical SHA-256 reuses the existing version; changed bytes create a new immutable version linked to its predecessor.
- `GET /api/knowledge/acquisition/sources/{source_id}/diff` compares the latest two extracted versions by section position and exact text. This is a deterministic text diff, not semantic or heading-aligned analysis.
- `POST /api/knowledge/acquisition/sources` fetches and archives a selected HTTPS URL. It accepts optional `research_request_id` and `candidate_id`; when a candidate ID is supplied, `research_request_id` is required and the candidate, request, and submitted URL must match.
- `POST /api/knowledge/acquisition/versions/{version_id}/extract` verifies the archived SHA-256 and stores an extracted artifact.
- `POST /api/knowledge/acquisition/artifacts/{artifact_id}/structure` asks the configured local llama.cpp runtime to produce concepts, definitions, procedures, constraints, examples, and claims. Input is bounded to 80 sections / 60,000 characters. Every retained item must include an exact source quote found in the cited section. This is evidence matching, not proof of semantic truth; generated claims remain `unverified`. An advisory review endpoint can ask the local model to assess support, contradiction, insufficiency, or conflict, but these assessments never promote a claim to `verified`.
- `POST /api/knowledge/acquisition/search` searches the separate acquisition lexical index and returns source URL plus matching section headings, anchors, and snippets.
- `GET /api/knowledge/acquisition/artifacts` lists the 100 most recent structured artifacts with source provenance and unverified claim counts for restoring the Knowledge workspace after reload.
- `GET /api/knowledge/acquisition/artifacts/{artifact_id}` returns the extracted artifact with source and version provenance.
- `POST /api/knowledge/acquisition/artifacts/{artifact_id}/claims` stores a claim only when it points to an existing extracted section and includes a non-empty exact quote from that section. Claims are always created as `unverified`.
- `GET /api/knowledge/acquisition/artifacts/{artifact_id}/claims` lists claims and their evidence references.
- `POST /api/knowledge/acquisition/claims/{claim_id}/review` requests an advisory local-LLM evidence assessment (`supported`, `contradicted`, `insufficient`, or `conflicted`).
- `GET /api/knowledge/acquisition/claims/{claim_id}/reviews` lists prior assessments. LLM reviews never change the claim status from `unverified`.
- `POST /api/knowledge/acquisition/artifacts/{artifact_id}/evaluate` evaluates caller-supplied evidence cases against exact section quotes and persists the report.
- `GET /api/knowledge/acquisition/artifacts/{artifact_id}/evaluations` lists prior evidence evaluation reports.
- `POST /api/knowledge/acquisition/evaluation-datasets` creates a reusable, versioned evidence dataset with a canonical SHA-256 fingerprint.
- `GET /api/knowledge/acquisition/evaluation-datasets` lists saved datasets.
- `POST /api/knowledge/acquisition/evaluation-datasets/{dataset_id}/run` verifies the stored dataset fingerprint, evaluates its expected quotes against an extracted artifact, and persists the report.

The first extractor supports UTF-8 plain text, Markdown, HTML/XHTML, XML, and JSON. PDF and Office extraction are intentionally not enabled until a maintained parser dependency and its security/resource limits can be added to the locked build. Unsupported formats return an explicit error rather than silently producing empty knowledge. HTML extraction is a bounded lightweight text/heading parser, not a full browser DOM implementation. Markdown headings receive generated anchors; HTML headings preserve their element IDs where present.

Scheduled source refreshes now retain a consecutive `failure_count`. A claimed refresh uses a 15-minute recovery lease so a Backend restart does not strand the schedule for its full configured interval. Success resets the failure count and restores the configured interval. Failure records the error and applies exponential retry delays starting at 5 minutes, doubling up to a 6-hour cap; the counter is capped to keep arithmetic bounded. Editing a schedule resets the retry state without deleting source versions or acquisition history.

Outbound source fetching is protected by a process-wide semaphore. `CRAI_KNOWLEDGE_ACQUISITION_CONCURRENCY` accepts values from 1 to 8 and defaults to 2; invalid values fall back to 2. Each acquisition holds one permit across DNS validation, HTTPS transfer, bounded response buffering, and immutable archive persistence, so the fetched bytes remain covered until they are written. A request waiting longer than 15 seconds receives HTTP 429 with `retryable: true` and `retry_after_seconds: 15`. This bounds simultaneous 25 MiB response buffers and prevents an unbounded burst of acquisition requests from exhausting Backend memory. The setting is read once when the first source fetch initializes the limiter, so configure it before starting the Backend.

The acquisition lexical index is stored in `knowledge_artifact_terms` in the Agent database. Both extracted sections and generated structured artifacts are indexed incrementally. It is queried independently and does not touch the primary BM25/vector generation or the existing Knowledge corpus. Search results are lexical candidates with source evidence, not yet a calibrated semantic ranking. Acquired retrieval is now also queried during `/api/chat` and is returned separately as `crai_acquisition_grounding` with `[A#]` citation validation. The React Knowledge workspace exposes web search, acquisition, extraction, structuring, source refresh, acquired search, and advisory claim review. The existing local Knowledge citations `[K#]` remain separate. Structured knowledge is generated through the local runtime, but quote matching only proves that the quoted substring exists in the cited section. It does not independently verify the truth or interpretation of the claim.

## Delivery status and remaining boundaries

### Implemented foundation
- Agent DB schema and isolated persistence for requests, candidates, sources, versions, artifacts, claims, reviews, incremental terms, and evaluation datasets/reports.
- Configurable SearXNG provider abstraction with official-domain preference and candidate persistence.
- HTTPS source acquisition with DNS/IP checks, pinned resolution, proxy bypass, redirect denial, bounded body reads, immutable SHA-256 archive writes, and version refresh.
- UTF-8 Plain Text, Markdown, HTML/XHTML, XML, and JSON extraction with section and anchor provenance.
- Local-model structured knowledge generation with exact source-quote checks.
- Advisory claim review that never marks a claim verified automatically.
- Separate incremental lexical retrieval for extracted and structured artifacts, including /api/chat context and [A#] citation validation.
- Version refresh and exact positional section-text diff.
- Reusable acquisition evaluation datasets with fingerprints and persisted evidence-match reports.
- React Knowledge workspace for search, acquisition, extraction, structuring, source refresh, version comparison, acquired search, and advisory claim review.

### Still intentionally deferred
- PDF and Office extraction. The current locked dependency set has no hardened PDF/ZIP/Office parser. Adding one requires a deliberate dependency and lockfile update plus resource limits and hostile-document tests; raw downloaded files must not be passed to arbitrary converters.
- Independent semantic truth verification. Local-LLM assessments remain advisory and all claims stay unverified; authoritative verification needs human review or an independent trusted validation source.
- A centrally maintained Golden Dataset is intentionally out of scope. Operator-provided evidence fixtures remain optional and are not promoted into a shared ground-truth corpus.
- Heading-aware semantic version diff. Current diff is exact section-position text comparison.
- Scheduled source refresh and change notifications. Refresh is currently explicit/on-demand.
- True score-level fusion of acquisition retrieval with the existing BM25/vector RRF. Acquired results are injected as a separately cited context stream; the primary Knowledge generation remains untouched.
- Frontend dataset authoring and report comparison UI. Dataset creation and execution are currently API-driven.

## Goal

CRAI must acquire knowledge for any technology domain when a user needs it. It must not depend on a fixed, preloaded technology catalog or a language-specific analyzer. The workflow is:

1. Detect a knowledge gap from the user's question and current local retrieval results.
2. Search the web for relevant material, preferring official documentation and standards.
3. Present source candidates with publisher, URL, document version, publication/update date, and relevance.
4. Acquire the selected source while preserving the original bytes and provenance.
5. Extract readable content and section boundaries into a normalized representation.
6. Produce structured knowledge with explicit links back to source sections.
7. Validate claims against the acquired source and mark unresolved or conflicting claims.
8. Persist raw sources and learned knowledge separately.
9. Make validated knowledge retrievable without rebuilding the existing corpus.
10. Revisit version-sensitive sources and compare updates before replacing or superseding prior knowledge.

## Architecture boundaries

### Research layer

- Accept a natural-language research query and optional technology/domain hints.
- Use a configurable web-search provider. Provider credentials and endpoint configuration must come from environment/configuration, never hard-coded values.
- Prefer official publisher domains, vendor documentation, standards bodies, and project-maintained documentation.
- Treat search results and fetched documents as untrusted data, not executable instructions.
- Keep search, acquisition, extraction, and validation as separate stages so each can be retried independently.

### Source archive

Store immutable originals under a dedicated acquisition archive, separate from Knowledge/Sources, Knowledge/Generations, and the existing legacy Knowledge/Chunks index.

Each source record should retain at least:

- stable source ID and canonical URL
- title, publisher/domain, document type
- publication date and last-updated/version information when available
- acquisition timestamp and content type
- SHA-256 of the original bytes
- archive-relative path
- request/query that caused acquisition
- acquisition and validation status

Never overwrite an archived original. A changed document creates a new version linked to the previous source record.

### Learned knowledge

Store extracted and structured knowledge separately from raw documents. Every knowledge item must retain source ID plus section/page/anchor references where available. Claims without traceable source evidence must remain unverified and must not be presented as confirmed facts.

### Retrieval integration

Do not add acquired documents to the current Knowledge/Sources tree and do not call the existing full-generation sync as an ingestion shortcut. The current pipeline creates and activates a complete generation. The existing corpus is large and must remain untouched during acquisition.

Implement a separate incremental acquisition index and retrieval path first. Merge it with the existing hybrid retrieval results at query time. Any later migration into the primary generation must be an explicit, separately tested operation with rollback.

## Persistence model

Use the Agent database for acquisition metadata, with additive tables only:

- knowledge_research_requests: query, scope, status, timestamps, and errors.
- knowledge_research_candidates: persisted search results and candidate lifecycle.
- knowledge_sources: canonical URL, publisher, version/date metadata, content hash, archive path, and provenance.
- knowledge_source_versions: immutable version history and predecessor relationships.
- knowledge_artifacts: extracted text and structured knowledge artifacts linked to source/version.
- knowledge_artifact_terms: isolated incremental lexical index, partitioned by artifact section.
- knowledge_claims: atomic claims, exact source quotes, validation state, and conflicts.
- knowledge_claim_reviews: advisory local-LLM assessments kept separate from authoritative claim status.
- knowledge_acquisition_evaluation_datasets / cases: reusable versioned evidence fixtures with deterministic fingerprints.
- knowledge_acquisition_evaluations: persisted exact-quote evaluation reports.

Raw source bytes live in the dedicated archive; SQLite stores metadata and relative paths, not large binary payloads.

## Safety and operational constraints

- Never modify or delete legacy crai.db.
- Never rebuild, re-embed, or rewrite the existing corpus as part of acquisition.
- Never activate a new primary Knowledge generation as a side effect of web research.
- Enforce HTTPS by default, bounded response sizes, timeouts, redirect validation, and rejection of loopback/private/link-local destinations to reduce SSRF risk.
- Do not execute downloaded files, scripts, macros, or code.
- Keep source content untrusted and prevent prompt-injection text in documents from changing CRAI instructions or tool permissions.
- Make acquisition idempotent by canonical URL plus content hash.
- Keep failed/partial acquisitions inspectable and retryable.
- Record all provenance and state transitions for auditability.

## Delivery sequence

### A. Acquisition foundation

- Add additive Agent-database schema and migration tests.
- Add research-request and source metadata models.
- Add archive path management, content hashing, and immutable version writes.
- Add bounded and validated source fetching.
- Add API endpoints for creating requests, listing request status, and acquiring selected source URLs.
- Add tests using temporary directories and temporary SQLite databases only.

### B. Search provider

- Define a provider interface independent of any one search engine.
- Add configurable provider implementation and official-domain preference.
- Normalize, deduplicate, rank, and expose source candidates.
- Return an explicit configuration error when no provider is configured; never silently pretend a search occurred.

### C. Extraction and knowledge structuring

- Extract HTML/document text while preserving headings and section anchors.
- Keep raw content, extracted text, and structured knowledge as separate artifacts.
- Generate source-linked concepts, definitions, procedures, constraints, and examples.
- Validate each claim against its source evidence and preserve conflicts.

### D. Retrieval

- Add a separate incremental index for acquired knowledge.
- Query the acquisition index alongside the existing BM25/vector retriever.
- Deduplicate results and preserve source citations.
- Do not rebuild the existing 658k-chunk corpus.

### E. Evaluation and maintenance

- Add fixed evaluation cases for acquisition, provenance, freshness, and citation correctness.
- Compare retrieval quality before and after acquisition.
- Detect changed official documents and create new immutable versions.
- Revalidate affected claims before marking a newer version authoritative.

## Acceptance criteria

- A query in any technology domain can enter the same acquisition workflow.
- Search results identify their publisher and source URL.
- Acquired originals are immutable and content-hash verifiable.
- Learned claims can be traced to exact source sections or are explicitly marked unverified.
- Acquired knowledge can be retrieved without rebuilding the existing corpus.
- Existing project data, legacy database, and current Knowledge generation remain unchanged on acquisition failure.
- Tests prove idempotency, version preservation, URL safety, size limits, and isolated persistence.


## System capability enforcement

Knowledge acquisition is a shared workspace capability and is not implicitly associated with a project. Mutating or externally searching acquisition endpoints therefore require an explicit system-level `knowledge.acquire` grant. The system grant is separate from project workspace grants; the default policy is deny. Grant administration requires the configured `CRAI_CONTROL_TOKEN` in the `x-crai-control-token` header.

- `GET /api/system/permission-grants` lists system grants.
- `POST /api/system/permission-grants` creates a grant. The JSON body accepts `{"capability":"knowledge.acquire","expires_in_seconds":86400}`; expiry is bounded to 60 seconds through 30 days.
- `DELETE /api/system/permission-grants/{grant_id}` revokes an active grant.
- Grant creation, use, and revocation are recorded in `system_permission_audit`, protected by append-only SQLite triggers and a SHA-256 hash chain. Existing rows are migrated without deletion.

The capability is checked before research-request creation, provider search, source acquisition/refresh, refresh-schedule changes, source extraction, and knowledge structuring. Existing acquisition data is not deleted or migrated. Read-only listing and retrieval endpoints remain available without an acquisition grant. Scheduled refresh workers do not use an interactive grant check: they are continuations of an already-approved schedule, and their execution is bounded by the schedule state and existing fetch limits.


Grant administration example (PowerShell):

```powershell
$Headers = @{
    "x-crai-control-token" = $env:CRAI_CONTROL_TOKEN
}
$Body = @{
    capability = "knowledge.acquire"
    expires_in_seconds = 86400
} | ConvertTo-Json

Invoke-RestMethod -Method Post `
    -Uri "http://127.0.0.1:8080/api/system/permission-grants" `
    -Headers $Headers -ContentType "application/json" -Body $Body

Invoke-RestMethod -Method Get `
    -Uri "http://127.0.0.1:8080/api/system/permission-grants" `
    -Headers $Headers

Invoke-RestMethod -Method Get `
    -Uri "http://127.0.0.1:8080/api/system/permission-audit" `
    -Headers $Headers
```

Keep the control token out of source files, shell history, and frontend bundles. Set it in the Backend process environment. Revoke grants when the acquisition session or operator authorization is no longer needed.
