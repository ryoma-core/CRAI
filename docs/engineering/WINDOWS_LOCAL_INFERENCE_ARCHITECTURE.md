# CRAI Windows-First Local Inference Architecture

**Status:** Normative platform boundary  
**Primary workstation:** Windows 11 x64  
**Applies to:** Local chat/generation LLM, embedding inference, and the primary CRAI desktop execution path

## 1. Non-negotiable inference boundary

The user's primary local LLM and embedding model run on the Windows workstation as native Windows processes. The expected local topology is:

| Service | Host | Default endpoint | Runtime |
|---|---|---|---|
| Generation LLM | Windows workstation | `http://127.0.0.1:8081` | Windows-native llama.cpp server with NVIDIA CUDA |
| Embedding model | Windows workstation | `http://127.0.0.1:8082` | Windows-native embedding runtime |
| CRAI Backend | Windows workstation for local-first use | `http://127.0.0.1:8080` | Rust/Axum |
| CRAI Frontend | Windows workstation or separately hosted UI | configured CRAI API | React/TypeScript |

Linux, WSL, Docker, or OCI must not be required to start, load, or use the primary local generation or embedding models. Do not move the user's chat LLM to Linux because an unrelated optional model provider has Linux requirements.

## 2. Windows implementation requirements

- Use Windows-native executable discovery and process lifecycle management for local llama.cpp.
- Use the configured Windows CUDA build and validate the active NVIDIA device through runtime health/metadata rather than assuming GPU availability.
- Keep generation and embedding endpoints loopback-bound by default.
- Resolve model paths from explicit CRAI configuration and Windows paths; do not hardcode developer-specific drive letters.
- Report model identity, quantization, context size, runtime health, and GPU/runtime errors from the live process. Never fabricate model metadata.
- Treat generation and embedding as separate services with independent health checks, timeouts, resource budgets, and restart behavior.
- Preserve the ability to run backend unit tests in Linux CI, but do not treat Linux CI as evidence that Windows CUDA inference works.

## 3. Platform responsibilities

Windows is the primary product execution and local inference platform.

Linux may remain in the repository for clearly separate purposes:
- OCI-hosted preview/control-plane infrastructure and Docker image builds.
- GitLab CI compilation and portable Rust unit tests.
- Linux operating-system knowledge, documentation, and code-analysis domains.
- Explicitly optional third-party providers whose upstream software does not support Windows.

These Linux uses must never become hidden runtime dependencies of the Windows local LLM, embedding pipeline, or normal CRAI startup path.

## 4. Optional specialist providers

Image-to-3D, image generation, speech, or other specialist models are not the primary CRAI chat LLM. Each provider must be independently enabled, versioned, licensed, health-checked, and disableable. A provider that requires Linux/WSL (for example, a specific upstream TRELLIS.2 release) must be described as an optional external service. Its absence must not prevent core chat, retrieval, embedding, or project engineering workflows from operating.

The Windows Asset Agent remains the local execution worker for Blender, Bevy, and approved workstation toolchain jobs. A separate provider endpoint may be configured for a specific asset job, but that endpoint must not be confused with `CRAI_HOST`, `CRAI_MODEL`, the generation runtime, or the embedding runtime.

## 5. Validation matrix

| Validation | Required environment | What it proves |
|---|---|---|
| Rust formatting/check/unit tests | Windows local; Linux CI may provide a secondary portability signal | Source correctness for the tested target |
| llama.cpp process startup and `/props` | Windows | Native generation runtime startup and model metadata |
| CUDA device and VRAM checks | Windows with the target NVIDIA driver/GPU | Actual GPU inference availability |
| Embedding health and fixture request | Windows | Embedding endpoint and model execution |
| Full CRAI chat/retrieval smoke test | Windows with both local model services | End-to-end local inference |
| OCI build/deploy | OCI Linux | Remote control-plane/preview packaging only |
| Optional specialist provider | Its explicitly documented host | That provider only, not core LLM availability |

A successful Linux Cargo build, container build, or CI job must never be reported as a successful Windows local LLM or CUDA E2E test.

## 6. Configuration and failure policy

- Keep generation and embedding URLs explicit and independently configurable, with loopback defaults for local workstation use.
- Fail health checks clearly when the expected local runtime is unreachable; do not silently redirect inference to an OCI or Linux host.
- Do not silently fall back from CUDA to CPU unless the user explicitly enables and can observe that fallback.
- Do not silently substitute a remote model/provider when a local model fails.
- Logs and UI status must identify the actual runtime endpoint and model metadata while avoiding exposure of full local model paths or secrets.
- Optional provider failure must be isolated to the feature using that provider.

## 7. Change-control rule

Any change that adds a Linux/WSL/Docker dependency to generation or embedding inference is an architecture change and must not be introduced as an incidental implementation detail. Keep the Windows-native inference path as the default and regression-test it on the actual workstation.
