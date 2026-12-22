# Evidence-Backed Dual Check

## Runtime behavior

Dual Check runs after a completed non-streaming Chat response. It is currently opt-in:

- `CRAI_DUAL_CHECK_ENABLED=1` enables verification.
- `CRAI_DUAL_CHECK_MAKER_MODEL` optionally selects the Maker model.
- `CRAI_DUAL_CHECK_CHECKER_MODEL` optionally selects the Checker model.
- When the two model variables are omitted, both roles use the request's selected model.

The two roles use separate model calls and separate system prompts. They may use different model IDs, but they share the configured CRAI runtime endpoint. Using the same model ID is role separation, not independent model weights.

## Claim and evidence flow

1. Maker extracts bounded, atomic factual claims from the generated answer.
2. For each claim, the backend queries the current execution's Elasticsearch `Evidence` and `Documents` workspace indices.
3. Candidate records are deduplicated by Chunk ID. Previously seen Chunk IDs are hard exclusions; previously seen Document IDs are only diversity hints, so a second useful Chunk from the same Document remains eligible.
4. The selected evidence snapshot is copied into the execution-scoped Evidence index with `claim_id` and `temporary_payload=true`.
5. Maker and Checker receive the same claim and identical evidence snapshot in separate model calls.
6. Deterministic CrossCheck compares polarity, direct relevance, scope, and source-family identity. Model agreement alone is not sufficient.
7. A conflict can trigger at most two additional retrieval rounds. Each round adds only unseen Chunk IDs and is bounded to 12 evidence items per claim.
8. Supported or Contradicted decisions are written to the Metadata decision ledger, then claim-scoped temporary payloads are removed.
9. Conditional and Insufficient decisions are written to the ledger and their temporary conflict payloads remain subject to the workspace's existing delivery ACK / TTL cleanup.

## Decision policy

| Decision | Rule |
| --- | --- |
| Supported | Maker and Checker agree on direct supporting evidence and no agreed contradiction is present. |
| Contradicted | Maker and Checker agree on direct contradictory evidence and no agreed support is present. |
| Conditional | Agents disagree, evidence scope does not match, or supporting and contradictory evidence coexist. |
| Insufficient | No mutually agreed direct evidence is available. |

Different source families are tracked independently. Multiple chunks from one source family do not increase the independent-family count.

## Resource limits

- Maximum claims per answer: 12.
- Maximum evidence items per claim: 12.
- Maximum retry rounds per claim: 2.
- Model call timeout: 30 seconds per call.
- Total post-generation verification budget: 90 seconds per Chat request.
- Evidence text passed to a verifier: 5,000 characters per item.
- Answer text passed to Maker: 16,000 characters.
- Elasticsearch cleanup is execution- and claim-scoped, limited to temporary payloads, and uses bounded batches.

The existing workspace TTL and delivery ACK cleanup remain the final safety net for unresolved conflicts and interrupted requests. Canonical Knowledge chunks are never deleted by claim cleanup.

## Operational notes

- Streaming responses return before post-generation verification and are not currently verified by this adapter.
- The feature defaults to disabled until accuracy, latency, and Elasticsearch cleanup behavior have been evaluated.
- The two verifier roles can use separate model IDs, but currently share one runtime URL.
- When any factual claim is Conditional, Insufficient, or Contradicted, the finalizer reconstructs the factual portion from Supported claims only and reports the number of excluded claims. If every claim is Supported or no factual claims were extracted, the original answer is preserved. Verification errors, timeouts, or missing workspace context fail closed with a localized verification-unavailable response, rather than returning unverified factual claims. The response includes a `crai_verification` status and decision trace.
- Elasticsearch E2E and full Chat E2E still need a dedicated integration test environment. Unit tests currently cover the deterministic CrossCheck decision rules and lifecycle transitions.
