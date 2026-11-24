# Independent Agent Runtime, Semantic Grounding, and Corpus Golden Data

## Independent Reviewer / Tester runtimes

The Agent orchestration already supports role-specific OpenAI-compatible runtimes. Configure separate processes and model identities before expecting parallel independent review:

| Role | Runtime URL | Model ID |
|---|---|---|
| Architect | `CRAI_AGENT_ARCHITECT_URL` | `CRAI_AGENT_ARCHITECT_MODEL` |
| Developer | `CRAI_AGENT_DEVELOPER_URL` | `CRAI_AGENT_DEVELOPER_MODEL` |
| Reviewer | `CRAI_AGENT_REVIEWER_URL` | `CRAI_AGENT_REVIEWER_MODEL` |
| Tester | `CRAI_AGENT_TESTER_URL` | `CRAI_AGENT_TESTER_MODEL` |

Each runtime must expose `/v1/models` and `/v1/chat/completions`. Reviewer and Tester are dispatched in parallel only when **both** the runtime URL and the selected model ID differ. Otherwise they are invoked sequentially and must not be described as independent parallel runtimes.

Inspect current configuration and the model IDs actually advertised by each runtime:

```http
GET /api/runtime/agent-matrix
```

The response includes `reviewer_tester.independent_review_ready`. It is true only when both endpoints are reachable, both requested model IDs are reported, the Reviewer and Tester runtime URLs are each distinct from the primary runtime and from each other, their model IDs differ, and the SHA-256 fingerprints for the primary, Reviewer, and Tester weight files are all present and distinct. The launcher supplies `CRAI_MODEL_SHA256`, `CRAI_AGENT_ARCHITECT_MODEL_SHA256`, `CRAI_AGENT_REVIEWER_MODEL_SHA256`, and `CRAI_AGENT_TESTER_MODEL_SHA256`; do not hand-edit these to aliases or labels. If a separate Citation Reviewer model is configured, also set `CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256` to that model file's SHA-256. The endpoint is diagnostic; it does not start or provision model servers.

## Citation Semantic Verification

Project-grounded chat responses receive a second model review after the final Agent follow-up response. The verifier receives each cited claim and only the retrieved source lines matching its cited path/line references. It returns one of:

- `supported`
- `partially_supported`
- `unsupported`
- `contradicted`
- `insufficient_evidence`

Configure a dedicated verifier independently when possible:

- `CRAI_AGENT_CITATION_REVIEWER_URL`
- `CRAI_AGENT_CITATION_REVIEWER_MODEL`

When unset, the verifier falls back to the Reviewer runtime/model. The result is recorded under `crai_project_grounding.semantic_verification`. A failed or malformed review is marked as a warning, never silently treated as a pass.

This is an LLM-based evidence judgement, not a formal proof of entailment. The verifier must remain conservative and cannot establish facts beyond the supplied source lines.

## Corpus-grounded Golden Dataset curation

The ANN query-set starter endpoint remains synthetic and explicitly unreviewed:

```http
POST /api/evaluation/ann/bootstrap-query-set
```

For actual corpus curation, first inspect real Chunk IDs and excerpts from the active Generation:

```http
GET /api/evaluation/ann/corpus-chunks?offset=0&limit=50
```

Optional `filter` searches source paths and chunk text. The endpoint returns bounded excerpts with the real `chunk_id` and `source_path`.

Create an immutable corpus-backed dataset by submitting curator-written questions and reviewed evidence labels:

```http
POST /api/evaluation/ann/corpus-datasets
Content-Type: application/json
```

Example:

```json
{
  "cases": [
    {
      "query": "How does the Knowledge Pipeline detect deleted source documents?",
      "language": "en",
      "domain": "knowledge_pipeline",
      "relevant_chunk_ids": ["<real-chunk-id>"],
      "rationale": "The cited source chunk describes the active and previous manifest comparison."
    }
  ]
}
```

The API validates every Chunk ID against the active Generation, binds the dataset to that Generation and embedding model, marks curator-supplied cases as `corpus_curated` and `reviewed`, and publishes a new immutable dataset. It does not fabricate a question or relevance label from the source excerpt. Curators must provide the natural-language query, relevant Chunk IDs, and rationale.

When the active Knowledge Generation changes, the old dataset remains tied to its original Generation and must not be silently reused as current labels.

## HNSW changed / deleted / reordered data

`POST /api/evaluation/ann/build-incremental` attempts append-only graph insertion. If the current embedding source is not an exact base-prefix plus delta-suffix, the endpoint safely builds a new immutable artifact from the full active Generation. It reports `build_mode` as either `append_only_incremental` or `safe_full_rebuild_fallback`. Neither mode switches the default retrieval backend.

## Asset QA rework

A failed approved generation job may create a follow-up job containing the prior QA report and bounded worker diagnostics. The follow-up is created in `awaiting_approval`, with a maximum of two rework attempts. It is never auto-approved or auto-executed. Cancellation does not create a rework job.

## Encoding diagnostics

The Knowledge Pipeline records the source encoding hint, byte offset, invalid sequence metadata, zero-byte count, and does not log raw source bytes. UTF-8, UTF-8 BOM, UTF-16LE BOM, and UTF-16BE BOM are distinguished. Legacy code pages are not guessed automatically.

The original problematic file and original runtime logs are still required to determine whether a specific failure is caused by a legacy encoding, a malformed sequence, a wrong file decoding path, or a downstream terminal/log encoding issue.


## Windows llama.cpp runtime launcher

Use the PowerShell script at scripts/Start-CraiIndependentAgentRuntimes.ps1 after obtaining two GGUF weight files that are each different from the primary CRAI model. It hashes the primary, Reviewer, and Tester files and refuses any duplicate weights, starts separate llama-server processes on loopback ports 8082 and 8083, checks /health and the exact /v1/models aliases, and sets role-specific environment variables.

Example (paths are illustrative):

```powershell
$env:CRAI_MODEL = "D:\Models\qwen3-8b-q4_k_m.gguf"
.\scripts\Start-CraiIndependentAgentRuntimes.ps1 -ReviewerModelPath "D:\Models\reviewer-model.gguf" -TesterModelPath "D:\Models\tester-model.gguf" -ContextSize 4096 -GpuLayers 0
```

The default is CPU-only offload (-GpuLayers 0) to avoid assuming available VRAM. Choose a higher value only after checking available GPU memory. Two concurrently loaded models consume RAM/VRAM independently.

By default, environment variables are set only in the current PowerShell process. Start/restart the CRAI backend from that session. Use -PersistUserEnvironment for a backend running as the same Windows user. If CRAI-Backend runs as an NSSM service account, run an elevated PowerShell and use -PersistMachineEnvironment so the service inherits the values after restart. These options persist configuration outside the current shell; use them deliberately. Logs and the PID/model manifest are written under %LOCALAPPDATA%\CRAI\agent-runtimes.

The script does not download models or claim runtime readiness until both health and model identity probes succeed.


Stop only the processes recorded by the launcher:

```powershell
.\scripts\Stop-CraiIndependentAgentRuntimes.ps1
```

Add -ClearPersistedEnvironment to remove user-level variables or -ClearMachineEnvironment to remove machine-level variables. The stop script verifies the recorded PID, executable path, model alias, and port before terminating a process.


## Corpus Golden Dataset export and submission

Export a bounded sample from the active local Knowledge Generation:

```powershell
.\scripts\Export-CraiCorpusGoldenTemplate.ps1 -BaseUrl http://127.0.0.1:8080 -MaxChunks 200 -OutputPath .\CRAI-Corpus-Golden-Template.json
```

An optional -Filter narrows the export by source path or chunk text. The script verifies that the Generation ID stays constant while paging and writes the real Chunk IDs, source paths, and excerpts. Query, domain, and rationale fields are intentionally blank; this is a curation worksheet, not a labeled dataset.

Edit the cases in the JSON file. Write a natural retrieval question, classify its domain, keep only the Chunk IDs that genuinely answer it, and provide a short relevance rationale. Remove chunks that are merely adjacent or topically similar but do not answer the query.

Submit only after every case is reviewed:

```powershell
.\scripts\Submit-CraiCorpusGoldenDataset.ps1 -TemplatePath .\CRAI-Corpus-Golden-Template.json -BaseUrl http://127.0.0.1:8080
```

The API checks the expected Generation ID, validates all Chunk IDs against the active corpus, and stores a new immutable dataset. If Knowledge Sync or Rebuild changed the active Generation after export, submission fails with HTTP 409 and the chunks must be exported again.


## Optional HNSW build after Knowledge activation

The default remains opt-in and does not change the active retrieval backend. To ask the Knowledge Sync/Rebuild pipeline to create an ANN artifact immediately after the new Generation and Retriever are activated, set:

```powershell
[Environment]::SetEnvironmentVariable("CRAI_ANN_BUILD_AFTER_KNOWLEDGE_PIPELINE", "true", "Machine")
```

Run the command from an elevated PowerShell when CRAI-Backend is an NSSM service, then restart that service. For a backend started from the current user session, use the User scope instead of Machine. The pipeline calls the same append-only incremental builder used by the explicit ANN endpoint. If the current Embedding JSONL is not an exact base prefix plus appended suffix, it safely publishes a full immutable rebuild instead. ANN build failure is reported in the pipeline response as ann_artifact_build and does not roll back an already activated Knowledge Generation. The flag defaults to disabled.


## Encoding root-cause evidence collection

When the Knowledge Pipeline logs an encoding failure, preserve the original file unchanged and collect a metadata-only report:

```powershell
.\scripts\Get-CraiEncodingDiagnostics.ps1 -Path "D:\Knowledge\problem-file.txt" -OutputPath ".\encoding-diagnostic.json"
```

The report contains the file SHA-256, BOM, strict decoder result, first invalid byte offset, zero-byte distribution, and a clearly labeled no-BOM UTF-16 heuristic. It never includes raw source content and never guesses a legacy code page. Provide the report together with the corresponding CRAI Knowledge Pipeline log excerpt and, when permitted, the original file. The actual root cause must be confirmed by comparing those artifacts; the heuristic alone is not proof.
