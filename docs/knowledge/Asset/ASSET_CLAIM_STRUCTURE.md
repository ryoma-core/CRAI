# Asset Claim Structure and Evidence Policy

## Scope

Asset Research currently extracts bounded sentence-level claim candidates from retrieved source excerpts. This increment adds a conservative Subject / Predicate / Object (SPO) hint for a small allowlist of explicit English relation patterns.

## Data contract

- `subject`, `predicate`, and `object` are nullable.
- `structure_status=heuristic_svo_v1` means only that a supported lexical pattern was segmented.
- `structure_status=unparsed` means no supported pattern was recognized.
- `validation_status` remains independent. Extracted claims remain `unverified`; SPO parsing never promotes a claim.
- The original `claim_text`, exact `evidence_quote`, `source_id`, and `source_sha256` remain the provenance authority.

## Contradiction candidates

The existing opposite-polarity detector now requires the matching claim to come from a different source record. Both claims are retained and marked `potential_conflict`; this is a cross-source lexical candidate, not semantic entailment or proof of contradiction.

## Explicit limitations

This parser is not a general NLP parser. It does not resolve pronouns, coreference, negation scope, temporal qualifiers, units, entity aliases, multilingual syntax, or semantic equivalence. It deliberately leaves unsupported sentences unparsed. Semantic entailment remains a separate future stage and must produce review candidates rather than automatic truth labels.

## Verification boundary

The repository connector can read and commit source files, but it cannot execute the Rust test suite or Windows acceptance runner in the user's workstation. The new unit tests are added but must be run in the Windows development environment before this increment is called tested or complete.
