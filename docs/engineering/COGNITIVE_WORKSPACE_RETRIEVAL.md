# Cognitive Workspace Retrieval Architecture

Date: 2026-12-18
Branch: crazy-ai/runtime-core
Status: Retrieval contracts implemented; concrete Set DB, CRAI KB, and Elasticsearch adapters are not yet connected.

## 1. Objective

Use the selected Nemotron 3.5 Bolt 74B-A9B as the reasoning engine while combining three distinct knowledge roles:

- Nemotron weights retain the model's pretrained language and reasoning capabilities.
- Set Database provides durable, curated, structured knowledge and verified Experience records.
- The existing CRAI Knowledge Base provides specialized source-document evidence and keeps its existing Qwen3-Embedding-0.6B retrieval contract.

The system does not attempt to extract or copy all information encoded in Nemotron's pretrained weights into Set Database. Model weights are not a practical, lossless export format for the model's latent knowledge. Set stores explicit, independently sourced and curated records that supplement, correct, scope, and update what the model knows.

## 2. Request flow

```text
User Request
    |
    v
Nemotron / Intent and Retrieval Planning
    |
    +------------------------------+
    |                              |
    v                              v
Set Database Reader           Existing CRAI KB Reader
curated Knowledge             source-document Chunks
verified Experience           existing Qwen embeddings
    |                              |
    +---------------+--------------+
                    |
                    v
          Bounded Candidate Gate
          count + byte limits
                    |
                    v
       Elasticsearch Cognitive Workspace
       request-isolated evidence documents
       fusion / filtering / ranking
                    |
                    v
          Selected Evidence + Provenance
                    |
                    v
             Rust WorkingSetManager
             bounded request lifetime
                    |
                    v
          Context Assembly / Token Budget
                    |
                    v
           Nemotron 3.5 Bolt 74B-A9B
                    |
                    v
             Answer + cited evidence
                    |
                    v
         Validator / Experience candidate
                    |
             explicit write approval
                    |
                    v
               Set Database
```

The retrieval coordinator is model-independent. Intent planning may be performed by Nemotron, but retrieval must remain callable without depending on model-generated source IDs or unvalidated instructions.

## 3. Responsibility boundaries

| Component | Responsibility | Must not do |
|---|---|---|
| Nemotron inference | Intent analysis, planning, reasoning, answer generation | Become the canonical source of retrieved facts |
| Set Database | Durable structured Knowledge, relationships, verified Experience, stable IDs | Store per-request prompt buffers |
| CRAI Knowledge Base | Existing document-derived chunks and current vector/BM25 retrieval | Re-embed or rewrite existing vectors because inference model changed |
| Elasticsearch Cognitive Workspace | Temporary request-scoped evidence fusion, filtering, ranking, provenance-preserving selection | Replace Set/KB source of truth or mutate existing KB indices |
| WorkingSetManager | Bounded request-owned memory and optional spill | Become durable knowledge storage |
| Validator/Writer | Verify candidate conclusions and prepare exact approved write payloads | Persist unverified model output as fact |

## 4. Elasticsearch request isolation

The Cognitive Workspace adapter must not write temporary evidence into existing CRAI KB indices. It must use an isolated request namespace or an equivalent request-scoped document lifecycle.

Required adapter behavior:

1. Create an isolated request namespace with a unique request identity.
2. Index only the bounded candidate records supplied by the retrieval coordinator.
3. Preserve original source kind, stable source record ID, category, provenance, and source retrieval score.
4. Fuse and rank candidates using the query and available metadata/text signals.
5. Return only the configured maximum number of selected records.
6. Delete the request namespace before successful completion.
7. Apply a short TTL and startup scavenger as fallback for cancellation, process crash, or failed cleanup.
8. Never delete, refresh, reindex, or mutate existing CRAI KB indices as part of request cleanup.

Existing Qwen embeddings remain unchanged. The workspace may use lexical and metadata fusion over retrieved candidates. It must not silently create a new embedding space or compare vectors from incompatible models/dimensions.

## 5. Bounded retrieval contract

The Rust coordinator applies:
- maximum candidate count per source;
- maximum candidate content bytes per source;
- stable-identity duplicate suppression;
- source-kind validation;
- finite score validation;
- maximum selected evidence count;
- selected evidence byte accounting.

The Set and KB adapters must enforce count and byte limits inside their readers/queries before materializing large result sets. Coordinator-side checks are defense in depth, not a substitute for bounded database reads.

The next ContextAssembler must apply a model-specific token budget after evidence fusion. Byte limits alone do not guarantee a token limit. Token counting must use the selected backend's tokenizer or a conservative, explicitly labeled estimate; it must not pretend byte count equals token count.

## 6. Evidence and conflict policy

Every evidence record keeps:
- source kind (SetDatabase or CraiKnowledgeBase);
- stable source record ID;
- category where available;
- content;
- provenance;
- source retrieval score.

Workspace ranking must not erase provenance. Conflicting claims remain distinguishable and should be passed to the reasoning/validation stage with their sources and applicability. A workspace score is retrieval relevance, not truth probability.

## 7. Implementation status

Implemented in runtime-core/src/cognitive.rs:
- source-kind and evidence-record contracts;
- bounded retrieval request;
- Set and existing CRAI KB provider interfaces;
- request-scoped Cognitive Workspace interface;
- coordinator that retrieves both sources, validates provenance/source identity, enforces count/byte bounds, removes duplicate identities, and validates workspace output;
- retrieval accounting summary.

Not yet implemented:
- concrete Set Database reader;
- concrete existing CRAI KB reader preserving its current Qwen vector contract;
- Elasticsearch request-scoped adapter and cleanup/scavenger;
- ContextAssembler and tokenizer-backed token budgeting;
- WorkingSetManager lifetime integration through inference completion;
- Nemotron backend adapter and model-format/runtime compatibility;
- Validator/Writer integration and approved durable Experience writes.

## 8. Safety and compatibility invariants

- No model weight extraction or automatic fine-tuning is implied.
- Existing CRAI SQLite, Elasticsearch, KB chunks, embeddings, BM25/HNSW artifacts, and Navigation data remain unchanged.
- Existing Qwen3-Embedding-0.6B vectors are not regenerated.
- Temporary workspace documents are never canonical knowledge.
- Set and KB evidence are independently attributable.
- All retrieval and context limits are enforced before prompt construction.
- No runtime, model, sync, migration, or database operation is performed by these contracts alone.
