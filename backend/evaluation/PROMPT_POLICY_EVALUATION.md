# Prompt Policy Evaluation

## Scope

The resolver reuses `CognitivePlan::from_question` and selects policy fragments using the existing intent, the actual Agent role, and the current execution stage. The initial intent is persisted as bounded control-plane metadata and reused by Agent follow-ups and resumed runs. The policy version, role, stage, and selected policy IDs are recorded in the Agent role-state audit output. Control-plane metadata is stripped before follow-up model requests. No second intent classifier is introduced.

Policy resolver contract version: `cr-prompt-policy/1.1.0`.

The resolved policy block now contains model-visible guardrails as well as audit IDs:
- Architect: bounded planning, evidence-first actions, and no unsupported execution claims.
- Developer: approved scope, source inspection, regression coverage, and no self-approval.
- Reviewer: independent diff/acceptance review with evidence-backed findings.
- Tester: acceptance validation and explicit separation of executed checks from inference.
- Asset Agent: job-spec compliance and validation before promotion.
- Execution stages: explicit guardrails for initial analysis, tool feedback, specialist reconciliation, repair, and final synthesis.

Role/stage policy IDs are recorded with the prompt policy metadata. The corresponding Rust tests verify both the IDs and the text actually inserted into model-visible prompts.

Policy metadata is attached to `crai_context_budget.prompt_policy`:

- `policy_version`: resolver contract version.
- `intent`, `role`, `stage`: the resolved execution context.
- `policy_ids`: stable identifiers for the policy fragments selected for the request.
- `detailed_engineering_policy`: whether the full engineering rule document was included.

Existing AgentRole instructions remain the canonical role behavior; the resolver avoids duplicating those long instructions and adds only stage-specific constraints not already covered. The regression fixtures are in `prompt-policy-regression-v1.json`. Rust tests assert expected intent, required policy IDs, and forbidden policy IDs for ordinary chat and Architect/Developer/Reviewer/Tester stages.

## Compare actual runtime tokens

Set this environment variable for the Backend process and restart it:

```powershell
$env:CRAI_PROMPT_POLICY_COMPARE = "1"
```

For each chat request and Agent follow-up, CRAI builds two copies of the same assembled request:

1. The previous keyword-routed behavior from the pre-resolver revision, including its original decision about whether Coding Profile and Engineering Rules were injected.
2. The role/intent/stage-resolved policy.

Both are sent to the active runtime's `POST /tokenize` endpoint. The comparison is returned in:

```text
crai_context_budget.prompt_policy_comparison
```

The report includes raw token counts when the active runtime `/tokenize` endpoint succeeds, counts with the existing safety margin, tokenizer method, and token delta. Raw token deltas are null when the endpoint falls back to a character estimate. `/tokenize` counts the concatenated message content and does not include server-side chat-template framing, so it is an exact tokenizer count for the measured content, not a full serialized chat-request count.

The comparison is opt-in because it adds two tokenizer requests per chat or Agent follow-up. Disable it by removing the environment variable or setting it to `0`.


## Paired answer regression replay

Use the replay runner to send the same question fixtures to two isolated Backend instances, one built from the baseline revision and one from the candidate revision. Both instances must use the same model, tokenizer, decoding settings, Knowledge generation, and tool availability. Keep their writable CRAI data roots isolated. Requests are sent sequentially to avoid concurrent GPU load.

Enable `CRAI_PROMPT_POLICY_COMPARE=1` on the candidate Backend to capture the previous keyword-routed versus resolved policy tokenizer counts in each candidate response.

```powershell
.\backend\evaluation\run-prompt-policy-regression.ps1 -BaselineBaseUrl http://127.0.0.1:8080 -CandidateBaseUrl http://127.0.0.1:8090 -OutputPath .\prompt-policy-regression-report.json
```

The report stores paired answer text, model identity, latency, policy IDs, tokenizer comparison, dataset SHA-256, and answer-change counts. The paired replay exercises the user-facing assistant route; Agent-role and execution-stage selection are separately covered by the Rust policy regression tests. It deliberately does not label changed answers as better or worse. Semantic correctness and task completion require reviewer assessment or a separately validated independent judge. A baseline/candidate model mismatch aborts the run.

## Quality regression

Run from `backend/`:

```powershell
cargo test prompt_policy
cargo test agent_policy_stage
cargo test developer_policy_stage
cargo test followup_budget_merge
cargo test prompt_token_measurement
cargo test cognitive_core
```

These tests validate policy selection and semantic coverage, not generated-answer quality. For answer-quality evaluation, replay the same reviewed question set against the same model/runtime and compare:

- task completion and omitted requirements;
- factual/evidence errors;
- invalid tool/action requests;
- role-boundary violations;
- verification claims unsupported by terminal results;
- prompt tokens and completion tokens.

Keep the dataset fingerprint, model identity, runtime context size, decoding parameters, and tool availability identical. A small fixture set is a regression smoke test, not statistically significant evidence of improved answer quality.

## Acceptance rule

Do not increase CRAI's quality score solely because prompt tokens decreased or tests were added. A score increase requires repeatable runtime evidence that policy violations did not increase and task quality did not regress.
