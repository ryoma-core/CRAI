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

Enter the 16-character code. The agent stores its device credential in `%LOCALAPPDATA%\CRAI\asset-agent.json`. Restrict access to this file to your Windows account. Revoke the paired agent in CRAI if the workstation is lost.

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

Supported initial jobs:\n- `static_prop`: `crate`, `pillar`, `sphere` pipeline smoke-test props.\n- `humanoid_character`: requires Blender 4.2+ and the MPFB2 Extension enabled. It creates an MPFB base human, applies a phenotype preset, adds the MPFB `game_engine` standard rig, and exports `.blend` + `.glb`. It does not yet create final hair/clothing, facial rig, authored animation clips, or a polished art-directed character.

## Safety notes

- Asset Project creation, pairing-code issuance, job creation, and approval currently follow CRAI's existing API access boundary. This slice does not add a separate user-authentication layer. Keep the CRAI API behind your trusted private access/reverse-proxy authentication boundary; do not expose these management routes to an untrusted public network.

- The agent accepts only the fixed `static_prop` and `humanoid_character` job types and their bundled reviewed scripts.
- The agent requires HTTPS for non-localhost backend URLs.
- The registered path is stored only on the workstation. The backend stores an opaque directory ID and display label.
- Jobs are created as `awaiting_approval`; only explicit approval moves them to the queue.
- Outputs are isolated under `.crai\jobs\`. No existing project files are overwritten.
- The local agent is currently a console process with a native folder picker, not yet a Windows tray service.
- The local credential file is not yet protected with Windows Credential Manager/DPAPI. Run `secure-agent-config.ps1` after pairing to restrict its ACL to your Windows account, and treat it as a secret.
- Cancellation, OS-level resource quotas, full sandboxing, revision branching/promotion, and automated Bevy re-import are subsequent slices.

## Artifact storage\n\nThe agent uploads `asset.glb` and `preview.png` after a successful Blender run. The backend stores them under `CRAI_ASSET_STORAGE` (default `./data/assets/<asset-project-id>/<job-id>/`). Set this to a persistent volume path in the backend environment before production use. The upload API accepts up to 128 MiB per artifact; configure any reverse proxy's request-body limit accordingly.\n\n## MPFB humanoid job

1. Install Blender 4.2+.
2. In Blender, open Edit > Preferences > Get Extensions, search for **MPFB**, and install/enable it.
3. Download the MakeHuman system asset pack for later skin/hair/clothes workflows. The current base-human + game-engine-rig slice does not require that pack to create its untextured basemesh.
4. In Asset Studio, choose **MPFB Humanoid**, choose a gender, write a brief, create the job, and explicitly approve it.
5. The agent executes the bundled `create_humanoid_character.py`. It validates MPFB operators and scene-property schema before creating the base mesh and `game_engine` rig.
