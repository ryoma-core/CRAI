# CRAI Multi-Model Runtime and Vision Model Setup

## Hardware target

The initial local target is the Windows 11 workstation with Ryzen 9 7950X3D, 64 GB RAM, and RTX 4070 SUPER 12 GB VRAM.

## Initial Vision model

Start with **Gemma 3 4B IT, Q4_K_M** from the ggml-org/gemma-3-4b-it-GGUF distribution.

Gemma 3 vision inference requires both:
- the language model GGUF
- the matching multimodal projector (mmproj) GGUF

Keep both files in one model subdirectory under C:\RYOMA-AI\Models. The projector filename must begin with mmproj for llama.cpp model-directory discovery. Do not mix projector files from different model variants.

The 4B Q4 model is the baseline because the 12 GB VRAM budget must also accommodate the image encoder, KV cache, and compute buffers. Evaluate image quality before considering Gemma 3 12B. The 12B variant may require partial GPU offload and a smaller context.

## Download Gemma 3 4B Vision files

Install the Hugging Face CLI if it is not already available:

~~~powershell
py -m pip install --upgrade huggingface_hub
~~~

Then run the repository installer:

~~~powershell
.\scripts\Install-CraiGemma3Vision.ps1
~~~

It downloads only these two files from the official ggml-org GGUF repository:
- gemma-3-4b-it-Q4_K_M.gguf (about 2.49 GB)
- mmproj-model-f16.gguf (about 851 MB)

Both files are placed in C:\RYOMA-AI\Models\Gemma3-4B-Q4_K_M by default. The mmproj is mandatory for image input and must stay beside the matching text model.

## llama.cpp requirement

CRAI should use llama.cpp router mode, not launch and kill unrelated llama-server processes during every workspace transition.

Router mode starts llama-server without a default -m or -hf model and exposes model-management endpoints:
- GET /models
- POST /models/load with {"model":"<model-id>"}
- POST /models/unload with {"model":"<model-id>"}

The launcher creates a model preset with a 32K context for the existing Text model and an 8K context for Gemma 3 Vision. AutoFit is enabled by default: when the installed build exposes both `--fit` and `--fit-target`, llama.cpp selects the GPU layer count that fits the currently visible device memory while the configured context sizes remain fixed. If those options are unavailable, the launcher falls back to the explicit `-GpuLayers` value (default 99). To force the manual setting on a build that supports AutoFit, run `-AutoFit $false -GpuLayers 99`.

For a MoE Text model, CPU expert placement is available as an explicit opt-in. The launcher checks that the installed build exposes `--cpu-moe` before adding `cpu-moe = true` to the Text model presets. An optional GPU expert cache can be configured with `-MoeCacheMiB`, and `-MoeCacheCpuShare` controls the fraction of cache misses computed by CPU instead of uploading the host expert. Example (only for a model whose architecture is MoE):

~~~powershell
.\scripts\Start-CraiModelRouter.ps1 -EnableCpuMoe -MoeCacheMiB 4096 -MoeCacheCpuShare 0.15
~~~

The cache budget is included in the Backend VRAM estimate. CPU expert weights still require sufficient host memory and can reduce token throughput; this option is not enabled by default and does not make dense models benefit from MoE offload.

When the installed build exposes `--load-mode` and `--lazy-mode`, the launcher also selects `load-mode = mmap` and `lazy-mode = auto`. This keeps model data file-backed and enables llama.cpp's supported on-demand handling for eligible large tensors. It is not a general-purpose page migration engine, and the OS still controls the actual file-page residency. The exact Text model path can be overridden with CRAI_TEXT_MODEL_PATH or the TextModelPath parameter. The default path reflects the current workstation model path recorded for CRAI. The Gemma model path can be overridden with CRAI_VISION_MODEL_PATH or VisionModelPath.

The router launcher records the selected GGUF file sizes per profile. For the Vision profile it includes the single matching mmproj GGUF, and it accounts for split GGUF shards when the selected model uses the standard -00001-of-NNNNN naming pattern. The estimate still does not include additional runtime allocations for the vision encoder, graph buffers, allocator fragmentation, or concurrent Embedding Runtime allocations. Keep the first Vision load at 8K context and verify actual VRAM with nvidia-smi.

The router's --models-max 1 setting constrains the system to one loaded model at a time. --no-models-autoload prevents a request from silently loading an unapproved model. CRAI's Runtime Manager must explicitly load the selected model, verify its state, route requests with the exact model ID, and recover to the previous profile if loading fails.

The --models-dir option discovers local GGUF models. A multimodal model directory should contain the text GGUF and its matching mmproj GGUF.

## Tiered memory placement planning

The Backend Runtime status response now includes `tiered_memory_plan`. It is a conservative capacity plan, not a live allocator map and not a weight migration engine. The Runtime status endpoint also exposes `model_memory` from llama.cpp `GET /models` when the installed server reports that field; older builds return `not_reported` rather than fabricating usage.

Inputs:

- `CRAI_TEXT_MODEL_WEIGHTS_MIB` and `CRAI_VISION_MODEL_WEIGHTS_MIB`: written by the router launcher from the selected GGUF files. The Vision value includes the unique `mmproj*.gguf` file.
- `CRAI_VRAM_RESERVE_MIB`: VRAM headroom to preserve; defaults to 1024 MiB.
- KV cache: derived from `CRAI_KV_CONTEXT_TOKENS`, `CRAI_KV_LAYERS`, `CRAI_KV_HEADS`, `CRAI_KV_HEAD_DIM`, and `CRAI_KV_ELEMENT_BYTES`. If the estimate is unknown, the planner reports `unknown` rather than assuming zero.
- `CRAI_COMPUTE_BUFFER_MIB`: compute-buffer reserve; defaults to 512 MiB.
- Host RAM: available memory is queried through Windows `GlobalMemoryStatusEx` or Linux `/proc/meminfo` (`MemAvailable`). `CRAI_SYSTEM_RAM_AVAILABLE_MIB` can override the sample. `CRAI_SYSTEM_RAM_RESERVE_MIB` defaults to 4096 MiB.
- `CRAI_NVME_CACHE_BUDGET_MIB`: optional configured file-backed capacity; defaults to 0 MiB.

Live free VRAM is device-wide, includes current process allocations, and may change before model loading. The planner does not estimate memory that would be reclaimed by unloading the currently active model, so a plan taken while another model is resident can be conservative.

The planner places the estimated model weight footprint in order: GPU VRAM, host RAM, then the configured NVMe-backed tier. If required inputs are missing or the configured tiers cannot contain the model, the plan reports `unknown` or `insufficient_capacity`. It does not launch a model, alter `--n-gpu-layers`, pin pages, prefetch blocks, or guarantee runtime performance. llama.cpp remains responsible for actual layer placement and file-backed loading.

## Model IDs and Backend configuration

The launcher defaults to the recorded Text model path. Vision is optional and is auto-detected from the historical Gemma 3 default path only when that file exists. To explicitly enable Vision, install the Gemma GGUF plus its matching mmproj and pass its path (or set CRAI_VISION_MODEL_PATH). If the Text model is stored elsewhere, pass its path explicitly:

~~~powershell
.\scripts\Start-CraiModelRouter.ps1 -TextModelPath "C:\path\to\your-text-model.gguf"
~~~

The Text model is required. Vision is optional: when CRAI_VISION_MODEL_PATH or VisionModelPath is explicitly supplied, the launcher requires that GGUF and exactly one matching mmproj*.gguf, then verifies that the discovered model advertises image input. When no Vision path is explicitly configured and the historical default Gemma file is absent, the launcher starts in Text-only mode. In Text-only mode it writes no Vision preset, clears stale CRAI_VISION_MODEL_ID and CRAI_VISION_MODEL_WEIGHTS_MIB user/process environment values, and reports that image/Asset Vision inference is unavailable. The launcher always saves CRAI_TEXT_MODEL_ID and saves CRAI_VISION_MODEL_ID only when Vision is configured. Restart CRAI Backend after the launcher completes so it inherits the new environment.

To inspect the IDs manually:

~~~powershell
$models = Invoke-RestMethod http://127.0.0.1:8081/models
$models.data | Select-Object id, status
~~~

Do not guess model IDs from folder names. When Vision is enabled, its model ID must refer to an image-capable model entry whose directory also contains its matching mmproj file. In Text-only mode there is intentionally no Vision model ID.

## Start the router

From the CRAI repository root, after confirming the installed llama.cpp build exposes router options:

~~~powershell
.\scripts\Start-CraiModelRouter.ps1
~~~

The script:
1. Resolves the installed llama-server.exe.
2. Checks that the build supports --models-dir, --models-max, and --no-models-autoload.
3. Refuses to take over an occupied port.
4. Starts the router on 127.0.0.1:8081.
5. Uses one loaded model at a time.
6. Checks /health and /models.
7. Writes logs and the PID under %LOCALAPPDATA%\CRAI\runtime-router.

The script does not terminate an existing server or modify machine-wide environment variables.

If the installed llama.cpp build does not expose the required options, upgrade llama.cpp before switching CRAI to router mode. Do not assume an older 0.9.0-dev build supports model routing; the script checks the actual executable help output.

## Profile behavior

| Workspace | Model profile | Expected GPU residency |
|---|---|---|
| Chat / Projects / Archive / Knowledge | Text model | Text model only |
| Asset Workspace | Optional Vision model (for example Gemma 3) | Available only when a Vision model is configured |
| Switching | Transition | Drain requests, load target, verify, then publish profile |

The Backend must own profile switching. The browser must never call llama.cpp model-management endpoints directly.

## Required safety behavior

- Serialize profile changes with a backend lock.
- Drain or reject conflicting model requests during a transition.
- Never unload a model while a request is still using it.
- Verify the target model appears as loaded before changing the active profile.
- On load failure, restore the previous model and keep the previous profile active.
- Treat a browser disconnect as a UI disconnect, not a cancellation of an approved Asset job.
- Keep Asset job execution independent from the lifetime of the Asset Workspace component.
- Use explicit model IDs in every /v1/chat/completions request. Never rely on whichever model happens to be loaded.
- Do not claim VRAM is free merely because a model is idle. Confirm unload status through /models.

## Implementation boundary

The repository contains the Backend Runtime Manager with profile leases and rollback, the Vision analysis API, Asset Workspace manual inspection, and a local verification script. The Router supports Text-only operation when no Vision model is installed; Vision-dependent Asset QA remains unavailable until a compatible Vision GGUF and mmproj are configured. These are implementation milestones, not proof of runtime correctness: actual llama.cpp compatibility, model loading, image inference, VRAM behavior, and failure recovery still require workstation verification. Automated Blender preview submission, persisted Vision QA reports, combined technical/visual acceptance, and approval-gated self-rework remain future implementation work.


## Local runtime verification

After installing the two Gemma files and starting the router, run the read-only preflight:

~~~powershell
.\scripts\Test-CraiVisionRuntime.ps1
~~~

This checks router health, discovers the exact Text and Vision IDs from the current user environment, confirms that both models are listed, and verifies that the Vision model advertises image input. It does not load or unload a model.

To exercise the Backend Runtime Manager's Asset -> previous-profile transition without sending an image:

~~~powershell
.\scripts\Test-CraiVisionRuntime.ps1 -RunSwitchTest
~~~

To perform an actual image inference using a local PNG, JPEG, or WebP file (maximum 8 MiB):

~~~powershell
.\scripts\Test-CraiVisionRuntime.ps1 -ImagePath "C:\path\to\render.png"
~~~

The script records the currently active profile, temporarily switches to Asset, invokes the existing Vision API, and attempts to restore the original profile in a finally block. A failed restore is reported as a warning and must be checked manually with GET /api/runtime/profile. The image is sent only to the configured local CRAI Backend; it is not uploaded to GitLab.

Useful manual checks:

~~~powershell
Invoke-RestMethod http://127.0.0.1:8081/health
(Invoke-RestMethod http://127.0.0.1:8081/models).data | Select-Object id, status, architecture
Invoke-RestMethod http://127.0.0.1:8080/api/runtime/profile
nvidia-smi
~~~

A successful preflight is not proof of successful image inference. The -ImagePath run is the end-to-end check for the Vision model. Afterward, inspect nvidia-smi and confirm the Backend reports the expected restored profile.

## Automated Asset Vision QA

For reworkable Blender generation jobs, the Backend now performs visual QA during worker result acceptance when the worker reports success:

1. It verifies the job is still running under the authenticated Asset Agent lease.
2. It loads the job's stored `preview.png`, checks its size (1 byte to 8 MiB), byte length, and PNG signature.
3. It acquires an Asset Runtime lease from RuntimeManager. The lease remains held during the Vision request so profile switching cannot unload the model mid-inference.
4. It sends the image to the configured local llama.cpp OpenAI-compatible endpoint and requests structured JSON.
5. It persists `vision-report.json` as a job artifact with model ID, preview SHA-256, byte size, confidence, findings, and timestamp.
6. The job succeeds only when Vision returns an explicit empty `visible_issues` set with confidence >= 0.75, and the existing Blender quality, GLB validation, and (for Blender -> Bevy E2E) Bevy verification gates also pass.
7. A report with visible defects (`needs_rework`) is included in the existing bounded rework feedback. Infrastructure failures (`failed`), missing/invalid previews (`blocked`), and low-confidence or malformed findings (`review_required`) fail closed but do not by themselves trigger wasteful Blender regeneration. A genuine technical QA failure can still trigger rework independently. Any follow-up job remains `awaiting_approval`; no automatic approval or execution is performed.

The report is available from the Asset Workspace as **Download Vision QA Report**. Missing previews, unsupported image bytes, invalid model JSON, unavailable Vision Runtime, or report persistence errors fail closed and do not silently pass visual QA.

Vision QA only evaluates what is visible in a single preview. It cannot establish hidden topology, UV validity, rig hierarchy, skin weights, animation quality, or runtime compatibility. Those remain the responsibility of the technical QA and Bevy verification stages.

## Remaining acceptance gates

The repository now contains an automated Backend Vision QA path for successful reworkable Blender jobs, persisted report artifacts, combined technical/visual acceptance, and integration with the existing approval-gated rework policy. Unit tests cover Base64 encoding, visible-issue extraction, and fail-closed Vision acceptance. These changes have **not yet been compiled or executed in this environment**.

The remaining gates are real workstation validation: build and test the Backend and Frontend, verify llama.cpp Router API compatibility, run Gemma 3 image inference, measure VRAM including mmproj overhead, execute a Blender Worker job end-to-end, and verify the generated report and approval-gated rework behavior against a real Asset project.


Runtime unit coverage also includes a mocked llama.cpp Router that verifies active leases drain before profile switching and that a failed target model load leaves the previous profile active after rollback. These tests are committed but have not been executed here because CI is deliberately skipped while the project quota is exhausted.
