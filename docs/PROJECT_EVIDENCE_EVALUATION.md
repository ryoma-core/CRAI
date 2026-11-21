# Project Evidence Regression Evaluation

## Scope

This regression suite covers the four requested project-evidence cases: project tree discovery, Korean-only code questions, missing WebSocket functionality, and nonexistent file citations. Identifier grounding is covered by the focused unit tests in `backend/src/project_evidence.rs`.

## Before / after comparison

| Case | Before the change | After the change (code-level expectation) | Runtime result |
|---|---|---|---|
| `src/ 구조를 보여줘` | Tree evidence depended on directory/structure keyword detection. | Every project-scoped chat receives a tree summary capped at 120 entries. | Not executed |
| Korean-only code question | ASCII-only tokenization could produce zero query terms. | Query tokenization accepts Unicode alphanumeric characters. | Not executed |
| Missing WebSocket feature | Keyword-triggered scan could miss broad project questions; absence is limited to scanned scope. | Project evidence collection runs for every project-scoped question and retains scan completeness metadata. | Not executed |
| Nonexistent file citation | Bracketed path/line citations were checked; inline code identifiers were not. | Invalid path citations and code-like backtick identifiers absent from collected evidence are marked unverified. | Not executed |

## Execution record

The machine-local CRAI Backend and llama.cpp runtime were not reachable from this GitLab-only editing session. Consequently, the evaluation harness was **not executed**, and live model identity / `n_ctx` could not be read from `GET /props`. The accompanying JSON file records the requested cases and explicitly stores null results rather than inventing outputs.

Run on the workstation after pulling the commits:

```powershell
$props = Invoke-RestMethod -Method Get -Uri "http://127.0.0.1:8081/props"
$props | ConvertTo-Json -Depth 10 | Set-Content .\backend\evaluation\project-evidence-runtime-props.json -Encoding utf8
`cargo test --locked project_evidence`
```

Then run the CRAI project-evidence harness against the connected project and replace each `result: null` with the raw observed output and status. Keep the date, model, and `default_generation_settings.n_ctx` from the actual runtime response.
