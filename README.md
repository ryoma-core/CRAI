# CRAI

CRAI is a local-first personal engineering assistant. This repository contains the Rust backend, React/Vite frontend, and the Windows Asset Agent. The local model runtime and the unified PowerShell launcher are installed separately under `CRAI_HOME`.

This README records the known Windows development workstation and the commands used to build, test, and run the current checkout. Values marked **not verified** must be checked on the target machine rather than guessed.

## Windows development workstation

| Item | Current local environment |
|---|---|
| OS | Windows 11 |
| Repository checkout | `D:\SaveProject\AI\CRAI` |
| CRAI runtime/data home | `D:\RYOMA-AI` (`CRAI_HOME`) |
| Shell | Windows PowerShell 5.1 |
| Rust toolchain | stable; `rustc 1.88.0`, `cargo 1.88.0` (last recorded) |
| Node.js | `v26.13.0` (last recorded) |
| npm | `11.20.0` (last recorded) |
| Blender | `5.0.1` at `C:\Program Files\Blender Foundation\Blender 5.0\blender.exe` |
| llama.cpp | `0.9.0-dev`, build `12144` (last recorded) |
| CPU | AMD Ryzen 9 7950X3D |
| Memory | 64 GB (2 × 32 GB; EXPO status not verified) |
| GPU | NVIDIA GeForce RTX 4070 SUPER, 12 GB VRAM |

The tool versions above are workstation observations, not repository-enforced version pins. Check the installed versions before diagnosing build differences:

```powershell
$PSVersionTable.PSVersion
rustc --version
cargo --version
node --version
npm --version
& "$env:ProgramFiles\Blender Foundation\Blender 5.0\blender.exe" --version
& "$env:CRAI_HOME\bin\llama.cpp\llama-server.exe" --version
```


## CI policy

Normal pushes to `master` and merge requests are expected to create GitLab CI pipelines. Do not use `[skip ci]` for routine development pushes. Fix the underlying verification failure and wait for the pipeline result. A push-triggered pipeline is not evidence of success until its jobs have completed successfully.

## Local runtime layout

Known local paths:

- Repository: `D:\SaveProject\AI\CRAI`
- Runtime home: `D:\RYOMA-AI`
- llama.cpp binaries: `D:\RYOMA-AI\bin\llama.cpp`
- Model: `%CRAI_HOME%\Models\Qwen3.6-35B-A3B\Qwen3.6-35B-A3B-Q4_K_M-verified.gguf`
- Embedding model: `D:\RYOMA-AI\Models\Qwen3-Embedding-0.6B\Qwen3-Embedding-0.6B-Q8_0.gguf`
- Runtime logs and PID files: `D:\RYOMA-AI\runtime`
- Asset Agent credential: `%LOCALAPPDATA%\CRAI\asset-agent.json`

Expected local service endpoints from the workstation launcher configuration:

| Service | Local endpoint | Purpose |
|---|---|---|
| Generation runtime | `http://127.0.0.1:8081` | Qwen3.6-35B-A3B through llama.cpp (current workstation selection) |
| Embedding runtime | `http://127.0.0.1:8082` | Qwen3-Embedding-0.6B |
| Backend | `http://127.0.0.1:8080` | CRAI API |
| Frontend dev server | `http://127.0.0.1:5173` | Vite development UI |

The following Generation Runtime settings are the **last recorded launcher values**, not a live reading: context size 8192, 99 GPU layers, Vulkan device `Vulkan1`, CPU-resident MoE weights (`--cpu-moe`), and reasoning budget 1024 tokens. The embedding runtime's last recorded values are context size 8192, 99 GPU layers, `--embedding`, and `--pooling last`. Confirm the running server before relying on these values.

Inspect the live generation runtime properties (including the effective context window) with:

```powershell
$props = Invoke-RestMethod -Method Get -Uri "http://127.0.0.1:8081/props"
$props.default_generation_settings | Format-List *
$props | ConvertTo-Json -Depth 10
```

The `/props` response verifies runtime-reported settings such as `n_ctx`; it does not necessarily expose every launcher argument. Verify `--cpu-moe`, the Vulkan device selection, and other process arguments from the running process command line:

```powershell
Get-CimInstance Win32_Process -Filter "Name = 'llama-server.exe'" |
    Select-Object ProcessId, CommandLine |
    Format-List
```

Set or verify the environment variables in the Windows user/system environment. Do not commit model paths containing private machine details, credentials, API keys, or secrets:

```powershell
$env:CRAI_HOME
$env:CRAI_MODEL
$env:CRAI_HOST
$env:CRAI_PORT
```

Known values: `CRAI_HOME=D:\RYOMA-AI`, `CRAI_HOST=127.0.0.1`, and `CRAI_PORT=8081`. `CRAI_MODEL` should point to the Qwen3.6-35B-A3B GGUF shown above.

The frontend Active Model panel reads model name, quantization, file format, and context size from the backend runtime-status API. The backend obtains these values from llama.cpp `GET /props`; unavailable fields are displayed as unknown rather than replaced with hard-coded model details. The full model path is not exposed to the UI.

## Build and verify from the repository root

Open Windows PowerShell and enter the checkout:

```powershell
Set-Location D:\SaveProject\AI\CRAI
```

### 1. Backend (Rust)

The backend manifest and lockfile are in `backend\`.

```powershell
Set-Location .\backend

# Resolve dependencies from the local Cargo cache and compile-check.
cargo check --offline

# Run tests and build the optimized Windows executable.
cargo test --locked
cargo build --release --locked

Set-Location ..
```

Expected release executable:

```text
backend\target\release\crai-backend.exe
```

The lockfile warning recorded in an earlier checkout is no longer treated as current state. Verify the checked-in lockfile with the `--locked` commands above; do not delete `Cargo.lock` or bypass `--locked` to hide dependency drift.


### 2. Frontend (React + TypeScript + Vite)

`frontend/package-lock.json` is checked in, so use `npm ci` for a reproducible install:

```powershell
Set-Location D:\SaveProject\AI\CRAI\frontend
npm ci
npm run build
npm run lint
```

The build script runs TypeScript project compilation followed by Vite production bundling. The dev server is started by `frontend/crai-web.ps1` and listens only on `127.0.0.1:5173`.

### 3. Windows Asset Agent

The helper script detects Blender from `BLENDER_EXE`, common Program Files installation paths, or `PATH`, then builds the optimized Rust executable:

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\asset-agent\build-agent.ps1
```

Expected executable:

```text
asset-agent\target\release\crai-asset-agent.exe
```

The Windows workstation successfully built this executable on 2026-11-20 and detected Blender 5.0.1 at the path listed above.

Pair the agent to a CRAI HTTPS backend using the one-time code created in Asset Studio:

```powershell
.\asset-agent\target\release\crai-asset-agent.exe pair https://YOUR-CRAI-HOST
.\asset-agent\target\release\crai-asset-agent.exe run
```

After pairing, protect the local credential file using the repository script:

```powershell
.\asset-agent\secure-agent-config.ps1
```

The agent is a local Windows process, not an OS sandbox. Register only a dedicated working directory, and keep the backend behind the trusted private access/reverse-proxy boundary described in [asset-agent/README.md](asset-agent/README.md).

## Run CRAI locally

### Unified workstation launcher

The workstation uses an installed PowerShell launcher at:

```text
D:\RYOMA-AI\bin\crai.ps1
```

The `crai` command is exposed through the local PowerShell profile. The launcher supports these actions and service selectors:

- Actions: `start`, `stop`, `restart`, `status`, `logs`
- Services: `runtime`, `backend`, `web`, `all`

Typical commands:

```powershell
crai start
crai status
crai logs
crai stop
```

A specific service can be selected, for example:

```powershell
crai start backend
crai start web
crai restart runtime
crai logs backend
```

**Important launcher/repository boundary:** `D:\RYOMA-AI\bin\crai.ps1` and the PowerShell profile are machine-local files and are not currently tracked in this repository. Earlier captured launcher versions used a hard-coded project directory of `D:\SaveProject\AI`, while the current checkout used for builds is `D:\SaveProject\AI\CRAI`. Verify that the installed launcher's project path points to this checkout before relying on `crai start`; otherwise it can start binaries/scripts from the old directory. The repository's `frontend/crai-web.ps1` is tracked and resolves its own project directory using `$PSScriptRoot`.

### Frontend-only start/stop/status

The checked-in frontend helper can be used directly from PowerShell:

```powershell
Set-Location D:\SaveProject\AI\CRAI\frontend
.\crai-web.ps1 start
.\crai-web.ps1 status
.\crai-web.ps1 stop
```

It runs `npm run dev -- --host 127.0.0.1 --port 5173 --strictPort`, writes logs/PID files under `$env:CRAI_HOME\runtime` (or `D:\RYOMA-AI\runtime` when `CRAI_HOME` is unset), and performs an HTTP readiness check.

### Direct backend run (diagnostics)

For foreground diagnosis after building:

```powershell
Set-Location D:\SaveProject\AI\CRAI\backend
.\target\release\crai-backend.exe
```

Use the unified launcher for normal multi-service operation once its repository path has been verified.

## Repair the Windows Backend Runtime endpoint

The Backend reads `CRAI_RUNTIME_URL` from its process environment. The compiled default is
`http://127.0.0.1:8081`, but an older NSSM service-level environment entry can override it
and keep the UI reporting the previous port (for example, 8083). The frontend intentionally
shows the endpoint returned by the live Backend API rather than pretending the configured
endpoint is correct.

After pulling this change, open an elevated PowerShell in the repository and run:

```powershell
.\scripts\Set-CraiRuntimeEndpoint.ps1
```

This updates only the `CRAI_RUNTIME_URL` entry in the `CRAI-Backend` NSSM
`AppEnvironmentExtra` registry value, preserves other service environment entries, and
sets the machine-level variable. It does not restart services unless requested. To apply
immediately:

```powershell
.\scripts\Set-CraiRuntimeEndpoint.ps1 -RestartBackend
```

Then verify:

```powershell
Invoke-RestMethod http://127.0.0.1:8080/api/runtime/status | ConvertTo-Json -Depth 5
```

The response should report `runtime_url: http://127.0.0.1:8081` and model metadata
from the live llama.cpp `/props` endpoint. If the model fields remain null, check
`http://127.0.0.1:8081/props` directly. The Environment panel now warns when Backend
reports a Generation Runtime endpoint other than port 8081.

## Logs and troubleshooting

The local runtime directory is `D:\RYOMA-AI\runtime`. Known log names include:

- `crai-server.log` / `crai-server-error.log`
- `crai-backend.log` / `crai-backend-error.log`
- `crai-web.log` / `crai-web-error.log`

Check `crai status` and the relevant error log before terminating a process manually. The launcher validates managed PIDs and refuses to stop unrelated processes; do not bypass that protection by killing processes solely by port or executable name.

## Current workstation verification record

Last recorded on 2026-11-20:

| Check | Result |
|---|---|
| Asset Agent Release build | **Passed**; Blender 5.0.1 auto-detected |
| Backend `cargo check --offline` | **Passed**; 24 packages resolved; five non-fatal dead-code warnings |
| Backend `cargo test --locked` | **Not verified on current HEAD**; not executed in this session |
| Backend `cargo build --release --locked` | **Not verified on current HEAD**; not executed in this session |
| Backend `cargo fmt -- --check` | **Failed on 2026-11-20**; full formatting has not been rerun on current HEAD |
| Frontend `npm ci` / `npm run build` / `npm run lint` | **Not verified on current HEAD**; not executed in this session |

Do not interpret an unrun test as a pass. Update this table when fresh command output is available.


## Configure the Knowledge data drive on Windows

The CRAI home is unified at `D:\RYOMA-AI`. Keep the runtime binaries, GGUF models,
configuration, logs, application data, and Knowledge library under this root. The
Knowledge-specific environment variables remain available when a separate data drive is
intentionally required. The Backend reads these service environment variables:

- `CRAI_KNOWLEDGE_DIR`: Knowledge storage root (contains `Sources`, `Catalog`, `Chunks`, `Generations`, etc.).
- `CRAI_KNOWLEDGE_SOURCE_DIR`: document source directory (defaults to `<CRAI_KNOWLEDGE_DIR>\Sources`).

For the current workstation, the confirmed data root is `D:\RYOMA-AI\Knowledge`.
Run the following from an elevated PowerShell after pulling the repository:

```powershell
Set-Location D:\SaveProject\AI\CRAI
.\scripts\Set-CraiKnowledgePaths.ps1 -KnowledgeRoot 'D:\RYOMA-AI\Knowledge' -RestartBackend
```

The script validates the root and confirms that its Sources tree contains files before
changing the Backend NSSM environment. It explicitly configures the root, Sources, and Catalog
paths so a stale catalog override cannot redirect Scanner output to another drive. It preserves all other NSSM environment entries,
does not copy, move, or delete Knowledge data, and restarts only CRAI-Backend when requested.
Verify the effective paths through:

```powershell
Invoke-RestMethod http://127.0.0.1:8080/api/knowledge/pipeline/status |
    ConvertTo-Json -Depth 5
```
