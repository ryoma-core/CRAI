# GC / PAS Answer Evaluation Dataset

This answer-evaluation dataset is a regression target for factual precision around
Active Directory Global Catalog (GC), Partial Attribute Set (PAS), and GC-dependent
logon behavior.

Run it through `POST /api/evaluation/answers/run` with one response per case.
Each response must include claim-level annotations and the exact citation IDs mapped
to source paths. The dataset checks expected-claim coverage and citation/source
structure; it does not independently prove semantic entailment. Human review of the
quoted source text remains required.

The regression cases intentionally distinguish:
- A GC's full writable replica of its own domain NC from partial read-only replicas
  of other domains' NCs.
- PAS attribute selection from object or naming-context selection.
- GC-dependent Universal Group Membership lookup from the qualified exception
  provided by Universal Group Membership Caching.

A response that says a GC replicates every complete domain NC, or that logon always
fails whenever a GC is unavailable, must not be treated as a correct summary.
