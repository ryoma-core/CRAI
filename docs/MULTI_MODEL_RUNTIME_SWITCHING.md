# CRAI Unified Qwen4 Runtime

## Architecture

CRAI uses one Qwen4-35B-A3B GGUF model for all generation workloads:

- General: conversation, code, reasoning, and engineering tasks
- Asset: image understanding, Blender render inspection, and visual Asset QA

General and Asset remain separate logical scheduling profiles. They share the same model ID and model file. Switching profiles must not unload and reload the same model. The Backend retains profile leases, admission control, rollback, and resource-budget mechanisms.

Qwen3-Embedding-0.6B remains a separate Embedding Runtime on port 8082. It is not a generation model and is not merged into Qwen4.

## Model location

Current workstation model path:

    D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf

The GGUF is split into three shards. The launcher validates the shard set and accounts for all shard sizes. CRAI_TEXT_MODEL_PATH identifies the primary shard. There is no separate Vision model path.

## Router startup

The repository helper is scripts/Start-CraiModelRouter.ps1. Its default context is 8192 tokens to match the current local Qwen4 runtime configuration. It:

1. Validates the model path and all GGUF shards.
2. Checks the installed llama.cpp router options before starting a process.
3. Refuses to take over an already-listening port.
4. Starts the router with one model preset and --models-max 1.
5. Discovers the selected model through GET /models.
6. Rejects an explicit non-image modality declaration. If this llama.cpp build omits architecture.input_modalities, startup warns and leaves final image verification to a real inference request.
7. Writes the discovered model ID and weight/MoE budget values to the primary CRAI_TEXT_* settings. Backend derives the Asset profile model ID from this same primary ID.

Example:

    $env:CRAI_HOME = "D:\RYOMA-AI"
    $env:CRAI_MODELS_DIR = "D:\RYOMA-AI\Models"
    $env:CRAI_TEXT_MODEL_PATH = "D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"

    .\scripts\Start-CraiModelRouter.ps1 -LlamaServerPath "D:\RYOMA-AI\bin\llama.cpp\llama-server.exe"

The router writes model settings to the interactive user's environment. When CRAI Backend runs as a Windows service, copy those settings into its NSSM service environment from an elevated PowerShell session:

    .\scripts\Set-CraiRuntimeModel.ps1
    .\scripts\Set-CraiRuntimeEndpoint.ps1 -RuntimeUrl "http://127.0.0.1:8081"

Restart CRAI Backend after both service settings are configured. Do not assume a Windows service inherits the interactive user's environment.

For the Qwen4 MoE architecture, CPU expert placement is opt-in and must be supported by the installed llama.cpp build:

    .\scripts\Start-CraiModelRouter.ps1 -EnableCpuMoe -MoeCacheMiB 4096 -MoeCacheCpuShare 0.15

Do not enable MoE cache options for a build that does not advertise the corresponding CLI options. CPU expert placement consumes host RAM and can reduce throughput.

## Backend behavior

The Backend initializes both General and Asset profiles from CRAI_TEXT_MODEL_ID. It does not read a separate Vision model environment variable, so stale service-level Vision settings cannot redirect Asset requests to an old model.

For the unified model:

- General and Asset leases resolve to the same Qwen4 model ID.
- Profile switching preserves logical profile state without unloading/reloading the same model.
- Asset memory estimates use the primary model weight and MoE cache values.
- Asset APIs continue to send text and image content to /v1/chat/completions.
- Existing Asset Vision API and Blender visual QA workflow remain in place.

## Image inference acceptance

A model filename or documentation claim is not proof of working image inference. Validate both metadata and a real request.

Preflight only:

    .\scripts\Test-CraiVisionRuntime.ps1

Profile transition:

    .\scripts\Test-CraiVisionRuntime.ps1 -RunSwitchTest

Real image inference:

    .\scripts\Test-CraiVisionRuntime.ps1 -ImagePath "D:\Path\To\asset-preview.png"

The test requires:

- Router health to return status=ok.
- Exactly one discovered Qwen4 model entry.
- If GET /models exposes input modalities, the model must include image; otherwise a real image inference request is mandatory.
- Backend General and Asset model IDs to match.
- The Windows Backend service environment to contain the primary Qwen4 model ID and weight budget.
- Asset profile readiness, reuse of the already-loaded Qwen4 model, and restoration of the previously active profile.
- For image tests, a completed Asset API response using the same Qwen4 model ID.

A successful preflight does not replace a real image inference test. Record the llama.cpp version, model shard hashes, request result, startup logs, VRAM, host RAM, and inference latency.

## Tiered memory placement planning

The Backend Runtime status includes tiered_memory_plan. This is a conservative capacity plan, not a live allocator map or a weight migration engine.

Relevant inputs:

- CRAI_TEXT_MODEL_WEIGHTS_MIB: total size of the Qwen4 GGUF shard set. The unified Asset profile uses this same value.
- CRAI_VRAM_RESERVE_MIB: VRAM headroom; defaults to 1024 MiB.
- KV cache: derived from CRAI_KV_CONTEXT_TOKENS, CRAI_KV_LAYERS, CRAI_KV_HEADS, CRAI_KV_HEAD_DIM, and CRAI_KV_ELEMENT_BYTES.
- CRAI_COMPUTE_BUFFER_MIB: compute-buffer reserve; defaults to 512 MiB.
- Host RAM: queried through Windows GlobalMemoryStatusEx; CRAI_SYSTEM_RAM_AVAILABLE_MIB can override the sample and CRAI_SYSTEM_RAM_RESERVE_MIB defaults to 4096 MiB.
- CRAI_NVME_CACHE_BUDGET_MIB: optional configured file-backed capacity; defaults to 0 MiB.

The planner places estimated model weights in GPU VRAM, then host RAM, then the configured NVMe-backed tier. Missing inputs or insufficient capacity produce unknown or insufficient_capacity; the planner does not change GPU layer placement or guarantee performance. Measure actual allocations with nvidia-smi during representative inference.

## Implementation boundary

The repository retains the Backend Asset Vision API, Asset Workspace inspection UI, automated Blender visual QA path, persisted reports, and approval-gated rework policy. This migration changes model identity and runtime configuration; it does not claim that the installed workstation build has passed real Qwen4 image inference.

The final workstation gates are Backend/Frontend build and tests, router API compatibility, a real Qwen4 image request, VRAM/RAM measurement, and a Blender Worker end-to-end run.
