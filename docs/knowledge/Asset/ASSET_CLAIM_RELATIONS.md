# Asset Claim Relations and Evidence Review

## Claim relation analysis

Research Job completion now builds a bounded pairwise relation graph over claims that have heuristic SPO fields and originate from different source records. Edges are persisted in `asset_research_claim_relations` and exposed as `claim_relations` in the Research Job API.

The first version uses an explainable lexical comparator:

- Subject and predicate must match case-insensitively.
- Object overlap is measured with token Jaccard similarity.
- Opposite polarity plus sufficient overlap produces `potential_contradiction`.
- Same polarity with high overlap produces `potential_entailment`.
- Lower qualifying overlap produces `related`.

Every edge records its confidence, method version, and rationale. The edge labels are candidate classifications, not semantic entailment verdicts. The algorithm does not understand paraphrases, quantifiers, time, units, modality, coreference, or domain context. No edge changes a Claim's validation status.

## Evidence-bound human review

A human Claim Review now stores the exact source SHA-256 copied from the Claim row at review time. This binds the disposition and rationale to the source snapshot that supplied the evidence. Historical review rows created before this migration retain an empty digest and are not retroactively attributed to a source hash.

The original source excerpt, quote, and source hash remain immutable evidence. A review can change Claim validation status but cannot rewrite source material.

## Validation boundary

Unit tests cover same-relation support candidates, opposite-polarity contradiction candidates, and unrelated subjects. The backend test suite and live Research Job/API flow still need to be executed in the Windows environment before this slice is considered runtime-verified.
