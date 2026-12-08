# Asset Claim Relations

## Candidate graph

Asset Research stores cross-source claim relations in `asset_research_claim_relations`.

The initial `lexical_spo_overlap_v1` pass is deliberately conservative:

- Subject and predicate must match case-insensitively.
- Object overlap is measured with token Jaccard similarity.
- Opposite polarity plus sufficient overlap produces `potential_contradiction`.
- Same polarity with high overlap produces `potential_entailment`.
- Lower qualifying overlap produces `related`.

These are candidate links only. Lexical overlap is not Natural Language Inference and never verifies a claim.

## Runtime NLI pass

After the lexical graph and draft brief are committed, Asset Research optionally invokes the configured CRAI chat runtime through its OpenAI-compatible `/v1/chat/completions` endpoint.

- The model receives bounded cross-source claim pairs and their source evidence quotes.
- The prompt explicitly treats source text as untrusted data and asks for directional entailment, mutual entailment, contradiction, or neutral.
- Only known claim-pair IDs and finite confidence values >= 0.75 are accepted.
- Model relations are stored separately as `runtime_nli_v1`; lexical relations remain intact.
- `relation_direction` records left-to-right, right-to-left, mutual, or undirected contradiction.
- Model output is a proposed relation, not factual verification. Evidence review and provenance remain required.
- Runtime errors, malformed JSON, and unavailable models do not fail the completed research job; the lexical graph remains available.

The current request is bounded to 48 claims, 96 cross-source pairs per research job, and 24 pairs per inference request. Each request has a 45-second timeout. The model ID is configured with `CRAI_ASSET_RESEARCH_MODEL`, defaulting to `default`. The model-reported confidence is not calibrated probability and must not be interpreted as one.

## Evaluation still required

The model's semantic accuracy is not yet certified. Evaluate directional entailment, contradiction, neutral pairs, negation, quantifiers, temporal qualifiers, numeric comparisons, and conflicting source evidence against a labeled golden dataset. Report per-class precision/recall, macro-F1, invalid-output rate, and confidence calibration before using the model relation as an automated decision.
