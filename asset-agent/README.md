# CRAI Local Asset Agent (Windows)

This is the first executable local-agent slice. The backend creates Asset Projects, pairs this agent, requests a native directory selection, and queues user-approved static-prop jobs. The agent polls over outbound HTTPS and invokes a reviewed, fixed Blender Python script. The LLM never supplies executable Python.

## Prerequisites

- Windows 10/11 x64
- Rust stable toolchain (MSVC target)
- Blender 4.2+ installed
- Access to the deployed CRAI HTTPS backend

## Build

From the repository root in PowerShell:

```powershell
cargo build --release --manifest-path .\asset-agent\Cargo.toml
```

The executable is `asset-agent\target\release\crai-asset-agent.exe`.

## Pair

Create an Asset Project in CRAI, generate its one-time pairing code, then:

```powershell
.\asset-agent\target\release\crai-asset-agent.exe pair https://YOUR-CRAI-HOST
```

Enter the 8-character code. The agent stores its device credential in `%LOCALAPPDATA%\CRAI\asset-agent.json`. Restrict access to this file to your Windows account. Revoke the paired agent in CRAI if the workstation is lost.

## Run

```powershell
$env:BLENDER_EXE = 'C:\Program Files\Blender Foundation\Blender 4.5\blender.exe'
.\asset-agent\target\release\crai-asset-agent.exe run
```

Keep the process running while CRAI requests a directory registration or runs an approved job. The folder picker appears on the workstation, not in the browser or OCI.

## First smoke test

1. Create an Asset Project and pair this agent.
2. Start the agent with `run`.
3. In CRAI, request local directory registration and select a dedicated empty test folder.
4. Create a static prop job with parameters such as `{"shape":"crate","scale":1.0}`.
5. Approve the job. The agent writes outputs under `<registered-root>\.crai\jobs\<job-id>\`.
6. Inspect `asset.blend` and `asset.glb` locally.

Supported initial shapes: `crate`, `pillar`, `sphere`. This is a pipeline smoke-test asset, not final character-generation quality.

## Safety notes

- The agent accepts only the fixed `static_prop` job type and bundled reviewed script.
- The agent requires HTTPS for non-localhost backend URLs.
- The registered path is stored only on the workstation. The backend stores an opaque directory ID and display label.
- Jobs are created as `awaiting_approval`; only explicit approval moves them to the queue.
- Outputs are isolated under `.crai\jobs\`. No existing project files are overwritten.
- The local agent is currently a console process with a native folder picker, not yet a Windows tray service.
- The local credential file is not yet protected with Windows Credential Manager/DPAPI. Restrict its ACL and treat it as a secret.
- Cancellation, process-tree termination, resource quotas, preview upload, artifact download, and revision promotion are subsequent slices.
