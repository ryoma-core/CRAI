# CRAI Local Asset Agent (Windows/Linux)

This is the first executable local-agent slice. The backend creates Asset Projects, pairs this agent, requests a native directory selection, and queues user-approved static-prop jobs. The agent polls over outbound HTTPS and invokes a reviewed, fixed Blender Python script. The LLM never supplies executable Python.

## Prerequisites

- Windows 10/11 x64 or Linux x86_64/aarch64
- Rust stable toolchain (MSVC target on Windows; native target on Linux)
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

Supported initial jobs:
- `asset_pipeline_e2e`: one explicitly approved composite run that generates an asset with Blender, requires the Blender QA report and GLB export, then launches the project's locked Bevy AssetServer example to load and spawn that GLB. Set `blender_job_type` to `static_prop`, `humanoid_character`, or `image_to_3d`. The final job result is reported only after the Bevy stage finishes.

- `static_prop`: `crate`, `pillar`, `sphere` pipeline smoke-test props.
- `animation_authoring`: takes an existing `.blend` file from the registered Asset Project, finds the requested armature (or first armature), preserves the source file, and writes a separate animated `.blend` + `.glb` output. It adds the baseline or combat clip set and requires structural/skinning animation QA before export.
- `modular_environment`: generates a modular PBR laboratory, corridor, or industrial-room kit. Width/length/height are bounded to 3-30 meters. The QA report includes module counts and box-collider metadata for Bevy-side entity/collider construction; collision proxies are metadata at this stage, not physics bodies automatically spawned by Bevy.
- `humanoid_character`: requires Blender 4.2+ and the MPFB2 Extension enabled. It creates an MPFB base human, applies a phenotype preset, adds the MPFB `game_engine` standard rig, and exports `.blend` + `.glb`. It generates seven separate baseline animation clips: `Idle`, `Walk`, `Run`, `Jump`, `Attack`, `Hit`, and `Death`. These are procedural blocking clips for controller integration and pipeline validation, not polished hand-authored animation. Hair and clothing can be selected from the installed MPFB asset library through `hair_asset` and `clothing_asset`. Humanoid base skin supports `skin_base_color` (linear RGB triplet), `skin_roughness`, and `skin_metallic` PBR parameters. Facial rig, blend shapes, final art direction, and polished authored motion remain future work.
- `image_to_3d`: supports either the TRELLIS.2-4B provider (24 GiB-class VRAM) or Stable Fast 3D (upstream default approximately 6 GiB VRAM). Set `CRAI_3D_PROVIDER_MODEL` to the matching approved model ID; see [provider setup](./providers/README.md).

## Linux strict sandbox

Linux x86_64/aarch64 supports an opt-in strict mode when the host provides Landlock ABI v5 (Linux 6.10 or an equivalent backport), permits seccomp filter installation, and runs the Asset Agent as a non-root user. Strict mode refuses EUID 0.

```bash
cargo build --release --manifest-path asset-agent/Cargo.toml
export BLENDER_EXE=/usr/bin/blender
export CRAI_ASSET_SANDBOX_MODE=required
./asset-agent/target/release/crai-asset-agent pair https://YOUR-CRAI-HOST
./asset-agent/target/release/crai-asset-agent run
```

Strict mode denies worker socket creation and TCP access, forces Cargo offline, and refuses to launch if the kernel policy cannot be installed. The parent Asset Agent retains its outbound backend connection. Worker signal syscalls are denied and cancellation is owned by the parent Job Object/process-group guard; workloads that require `kill`/`tgkill`-based internal process management may be incompatible. Interactive Blender review is unavailable in strict mode; use the default `resource` mode when GUI review is required.

Optional GPU device access must be explicitly granted to existing device nodes only:

```bash
export CRAI_ASSET_SANDBOX_DEVICE_PATHS="/dev/dri/renderD128:/dev/nvidiactl:/dev/nvidia0"
```

Only list nodes that exist on the host. This grants read/write/ioctl access to those devices and increases the GPU driver attack surface.

## Safety notes

- Asset Project creation, pairing-code issuance, job creation, and approval currently follow CRAI's existing API access boundary. This slice does not add a separate user-authentication layer. Keep the CRAI API behind your trusted private access/reverse-proxy authentication boundary; do not expose these management routes to an untrusted public network.

- Blender generation uses fixed reviewed job types and bundled scripts. Toolchain jobs use a separate explicit allowlist: `cargo test --locked --workspace`, `cargo build --locked --workspace`, validated `cargo run`, `npm run build`, `npm run lint`, `npm test`, and `python -m pytest -q -p no:cacheprovider`. Arbitrary shell commands and user-supplied executable arguments are not accepted.
- Cargo jobs require an existing `Cargo.lock`; npm jobs require an existing `package-lock.json` or `npm-shrinkwrap.json`. CRAI does not install or update dependencies as part of these jobs.
- Every job is created in `awaiting_approval` and must be explicitly approved before the paired worker executes it. Toolchain jobs run under the paired workstation account with a 15-minute timeout, cancellation polling, process-tree termination, bounded log tails, and a JSON report artifact.
- The agent requires HTTPS for non-localhost backend URLs.
- The registered path is stored only on the workstation. The backend stores an opaque directory ID and display label.
- Jobs are created as `awaiting_approval`; only explicit approval moves them to the queue.
- Toolchain jobs are limited to fixed Cargo, npm and Python commands. Arbitrary shell commands and executable paths are not accepted. The optional Cargo Run job accepts only a validated binary name and up to 16 bounded string arguments, passed directly without a shell.
- Outputs are isolated under `.crai\jobs\`. No existing project files are overwritten.
- The local agent is currently a console process with a native folder picker, not yet a Windows tray service.
- The local credential file is not yet protected with Windows Credential Manager/DPAPI. Run `secure-agent-config.ps1` after pairing to restrict its ACL to your Windows account, and treat it as a secret.
- Worker process-tree termination and finite OS resource quotas are implemented: Windows uses Job Objects with a CPU hard cap, job-memory ceiling, and active-process limit (default 16, configurable with `CRAI_ASSET_MAX_PROCESSES` from 1 to 1024); Linux uses isolated process groups plus inherited RLIMIT_AS/RLIMIT_CPU/RLIMIT_CORE/RLIMIT_NOFILE and PR_SET_NO_NEW_PRIVS. Unsupported operating systems fail closed rather than launching unbounded workers.
- Linux also has an opt-in strict worker sandbox: set `CRAI_ASSET_SANDBOX_MODE=required` (or `strict`) to require Landlock ABI v5 filesystem policy plus seccomp network/syscall restrictions. Strict mode clears the inherited environment to a reviewed allowlist, re-roots `HOME` and XDG config/data/cache directories inside the job workspace, forces Cargo offline, redirects caches/temp files into the job workspace, and refuses unsupported kernels or policy setup failures. It is headless-only; interactive Blender review is rejected.
- Strict mode requires an explicit worker working directory. It refuses root execution, denies namespace/mount and other privileged escape syscalls, and does not expose broad `/etc`, `/proc`, or `/dev` trees. Only a small set of non-secret system files and harmless device nodes is granted. Credential-store directories such as `.ssh`, `.aws`, `.azure`, `.gnupg`, `.kube`, `.docker`, `.pki`, `.password-store`, gcloud credentials, and desktop keyrings are rejected as explicit read/write grants. The job workspace is writable; project read roots are trusted inputs. Landlock's read-only directory profile includes Execute for traversal, so do not grant arbitrary untrusted roots. Common root-level `.env*`, `.npmrc`, `.yarnrc.yml`, `.netrc`, `.git-credentials`, `.pypirc`, `.cargo/config*`/credentials, `.git/config`, `.docker/config.json`, `.aws/credentials`, and `.azure/credentials` markers are checked, but this is not a complete secret scanner. Do not store secrets in granted project workspaces.
- GPU ioctl access is denied by default. Linux GPU rendering can be enabled only by explicitly listing existing DRM/NVIDIA/`/dev/kfd` character devices in `CRAI_ASSET_SANDBOX_DEVICE_PATHS`; this expands the host GPU driver attack surface.
- Windows strict mode currently fails closed because AppContainer/restricted-token filesystem and network isolation is not yet implemented. Windows Job Objects remain resource/process-tree controls only. Landlock+seccomp is not a container boundary and does not create separate mount, user, PID, or network namespaces.
- Strict-mode source tests are present but have not been executed on the current HEAD because the manual GitLab pipeline was rejected by CI quota exhaustion. See [Phase 4 OS Sandbox status](../docs/engineering/PHASE_4_OS_SANDBOX_STATUS.md).

## Artifact storage

The agent uploads `asset.glb` and `preview.png` after a successful Blender run. The backend stores them under `CRAI_ASSET_STORAGE` (default `./data/assets/<asset-project-id>/<job-id>/`). Set this to a persistent volume path in the backend environment before production use. The upload API accepts up to 128 MiB per artifact; configure any reverse proxy's request-body limit accordingly.

## MPFB humanoid job

1. Install Blender 4.2+.
2. In Blender, open Edit > Preferences > Get Extensions, search for **MPFB**, and install/enable it.
3. Download the MakeHuman system asset pack for later skin/hair/clothes workflows. The current base-human + game-engine-rig slice does not require that pack to create its untextured basemesh.
4. In Asset Studio, choose **MPFB Humanoid**, choose a gender, write a brief, create the job, and explicitly approve it.
5. The agent executes the bundled `create_humanoid_character.py`. It validates MPFB operators and scene-property schema before creating the base mesh and `game_engine` rig.


## Humanoid animation baseline

The MPFB humanoid generator authors independent NLA strips for `Idle`, `Walk`,
`Run`, `Jump`, `Attack`, `Hit`, and `Death`. Blender QA samples multiple points
inside each clip and checks evaluated armature motion. It also checks actual
skinned mesh deformation for locomotion clips. The Bevy reload harness requires
GLB animation import and plays all seven imported clips sequentially through an `AnimationPlayer`.

These clips are a functional baseline for animation state-machine integration,
not final character animation. Retargeted/mocap or artist-authored motion, root-
motion policy, foot locking, transition blending, upper-body layers, facial
animation, and per-character animation profiles remain future work.


## Request-driven animation authoring

Humanoid jobs accept `animation_profile` (`baseline` or `combat`), `animation_fps` (12-60), and `animation_clips` (an allowlisted array of additional clips). The baseline controller clips are always retained. The `combat` profile adds `Attack_1`, `Attack_2`, `Attack_3`, and directional `Hit_Front`, `Hit_Back`, `Hit_Left`, and `Hit_Right` clips. Each Action stores clip category, loop intent, and FPS metadata; Blender QA checks pose and skinned-mesh deformation for every supported combat clip.

Example parameters:

```json
{
  "animation_profile": "combat",
  "animation_fps": 30,
  "animation_clips": ["Attack_1", "Attack_2", "Hit_Left", "Hit_Back"]
}
```

The animation request extends the required locomotion/death set rather than removing it, preserving the existing Bevy controller contract.


## Modular environment generation

The `modular_environment` job produces a laboratory, corridor, or industrial-room kit from reusable floor, wall, column, rib, beam, lighting, service-pipe, and room-prop modules. Dimensions are specified in meters and constrained to 3-30 meters. The quality report includes a per-module box collision manifest (center and half-extents) that a Bevy project can use when constructing physics entities. The generator exports visual geometry to GLB; it does not silently add a physics-engine dependency or create runtime physics bodies.

Example parameters:

```json
{
  "environment_preset": "laboratory",
  "width": 8.0,
  "length": 12.0,
  "height": 3.5
}
```


## Independent animation job

Choose **Animation Authoring · Existing Rig** and provide a project-relative source path such as `characters/player.blend`. The source file is opened read-only from the job perspective: the generator saves a separate `asset.blend` and `asset.glb` under the job output directory. The selected armature can be specified with `armature_name`; otherwise the first scene armature is used. The `baseline` or `combat` profile and FPS controls are shared with humanoid generation. The composite Blender → Bevy E2E job can also use `animation_authoring` as its Blender stage.


## Extended Asset Authoring Jobs

The Asset Workspace exposes four additional independent Blender jobs:

- **Rig Retargeting** (rig_retargeting): opens a project-relative .blend containing source and target armatures, maps matching bones (or accepts an explicit bone_map), samples source Actions/NLA strips, and bakes retargeted target-armature Actions. root_motion supports in_place, preserve, and extract. The job adds muted IK authoring controls for recognized MPFB/Mixamo limb chains; they are deliberately muted during GLB export so baked motion remains deterministic.
- **Facial Animation** (facial_animation): authors Blink, Smile, Angry, Fear, and Jaw_Open shape-key actions. Existing shape keys are reused. Missing keys can be generated from named facial vertex groups (CRAI_Face_Blink_L, CRAI_Face_Blink_R, CRAI_Face_Smile, CRAI_Face_Angry, CRAI_Face_Fear, CRAI_Face_Jaw, with normalized short names also accepted). The mesh must have meaningful facial vertex groups or artist-authored shape keys; the generator does not guess facial topology.
- **PBR Texture Atlas** (texture_atlas): uses Cycles baking to produce Base Color, Roughness, Metallic, and tangent Normal maps, then assigns a single atlas material and exports the images both as PNG artifacts and embedded GLB textures. Supported resolutions are 512, 1024, 2048, and 4096. Multiple source meshes driven by different armatures, or multi-mesh shape-key merges, are rejected rather than silently breaking skinning/morph data.
- **Mesh LOD** (lod_generation): creates two to four decimated levels per selected mesh. Ratios start at 1.0 and strictly decrease; distance thresholds start at 0 and strictly increase. Shape-key meshes are rejected unless drop_shape_keys_for_lod=true. Rigged LOD copies retain their armature dependencies. GLB node names encode level and distance, and lod-manifest.json describes the generated groups.

### Bevy Runtime Integration

The Bevy reload harness now checks:

- GLB scene and mesh loading
- Named animation import and AnimationTransitions playback
- Locomotion transitions Idle → Walk → Run → Jump → Walk → Idle, with a 250 ms transition and an overlap assertion
- LOD visibility selection on both sides of every encoded distance threshold

For LOD jobs, the generated bevy_asset_runtime.rs artifact contains CraiAssetRuntimePlugin. Add that plugin to the game App to register LOD nodes and switch visibility based on the active Camera3d.

For environment jobs with collision metadata, the composite Blender → Bevy E2E job detects bevy_rapier3d or avian3d in the game's Cargo.toml and Cargo.lock. It creates fixed/static box collider entities from the collision manifest and verifies the entity count. The conversion accounts for Blender Z-up to glTF/Bevy Y-up coordinates and quaternion basis conversion. If both backends are present, choose physics_backend explicitly; if neither is installed, the E2E job fails instead of reporting a metadata-only pass. The generated bevy_asset_runtime_physics.rs adapter provides reusable collider-spawn helpers.

### Authoring Preconditions and Current Boundaries

- Rig retargeting currently requires source and target armatures in the same source .blend. Name-based mapping is conservative; unusual rigs should supply bone_map.
- IK controls are Blender authoring controls and are muted by default for GLB export. The retargeted animation is baked onto the target armature; GLTF does not carry Blender IK constraints.
- Facial shape-key generation is group-driven and intentionally conservative. It is not a replacement for facial landmark fitting or a sculpted facial rig.
- Texture baking requires Blender's Cycles bake support and can be expensive at 4K.
- LOD is mesh simplification plus runtime visibility selection. It does not yet perform silhouette-aware retopology or automatic per-level collision simplification.
- The physics E2E check verifies that the selected physics backend accepts the generated collider entities. It does not yet simulate gameplay contacts, friction tuning, or collision-event behavior.


The generated bevy_animation_controller.rs artifact contains CraiAnimationControllerPlugin. It builds an AnimationGraph from the imported named clips and drives Idle/Walk/Run/Jump, three-step Attack combos, directional Hit clips, and terminal Death from CraiAnimationInput. The game supplies movement speed, grounded state, attack presses, hit direction, and death state; the controller owns blend timing and the attack/hit action window. Insert the returned AnimationGraphHandle, AnimationTransitions, CraiAnimationClips, CraiAnimationInput, and CraiAnimationController on the same AnimationPlayer entity, then add CraiAnimationControllerPlugin to the game App.


Rig Retargeting accepts optional bone_map JSON (source bone name → target bone name), clip_names, and ik_chain_map. An explicit IK entry has chain_bone, end_bone, optional side (L/R), optional name, and chain_count (1–4). For example: [{"chain_bone":"shin.L","end_bone":"foot.L","side":"L","chain_count":2}]. If no IK map is supplied, the generator attempts MPFB/Mixamo-style limb-name detection. The generated IK constraints remain muted during export because Blender constraints are not represented in glTF; use the saved .blend as the editable IK authoring rig.


Facial Animation also adds a Blender object named CRAI_FacialControls with one custom property per generated blend shape (for example face_blink_l, face_smile, and face_jaw_open). Shape-key drivers are created but muted by default so the exported GLB's authored shape-key Actions remain authoritative. In the editable .blend, an artist can unmute the relevant driver to use the custom property as a manual control.


### Bevy facial morph runtime

The bevy_facial_runtime.rs module exposes CraiFacialRuntimePlugin, CraiFacialMorphMap, CraiFacialExpressionInput, and CraiFacialBlendState. Attach these components to the entity carrying Bevy MorphWeights. Build the morph map from facial_animation.morph_target_indices in quality-report.json, for example CraiFacialMorphMap::from_pairs([("Blink_L", 0), ("Blink_R", 1), ("Smile", 2)]). Set expression values through CraiFacialExpressionInput::set("Smile", 0.8). The runtime clamps weights and eases them toward requested values in Last, after animation evaluation, so body animation and direct facial controls can be driven concurrently. The facial module requires Bevy morph-target support to be enabled.


### Production quality evaluation

Asset QA now reports per-mesh topology counts, sampled UV triangle overlap, texture dimensions, skin-weight coverage/normalization/influence counts, sampled skinned-mesh displacement, and dense Walk/Run foot-contact sliding metrics. The pure metric helpers live in scripts/asset_quality_metrics.py and have standard-library unit tests in tests/test_asset_quality_metrics.py; run them from the asset-agent directory with python -m unittest discover -s tests. UV overlap is measured on a deterministic sample for very large meshes and the report marks sampled results. Texture Atlas jobs fail if the generated atlas exceeds the configured 1% UV overlap threshold or any baked map is smaller than the requested resolution.

Rig Retargeting now performs source/target rest-pose correction in world space, optionally detects planted foot intervals, creates IK foot targets with knee pole controls, and uses Blender visual NLA baking to write the constrained pose back into each Walk/Run action. Extracted root motion is a parent node for the target armature, so the same named glTF clip carries both the root transform and the retargeted body channels. Original source/target NLA track mute states are restored, and previous CRAI IK/foot-lock controls are cleaned before regeneration. Retarget QA reports per-foot sliding and evaluated skinned-mesh deformation.

For facial runtime, absence of a manual expression override leaves the glTF-authored facial clip untouched. Call CraiFacialExpressionInput::set to override a named morph target; call clear to blend all currently overridden expressions back to zero, or release(name) to hand that target back to the glTF facial AnimationPlayer.


The Bevy reload harness conditionally compiles the facial runtime module only when the Blender QA report contains exported morph-target indices. It then loads the GLB, locates a MorphWeights component, drives one exported target to 0.75 through CraiFacialRuntimePlugin, and requires a CRAI_BEVY_FACIAL_RUNTIME_OK result before marking the facial runtime verification successful.


## Strict worker sandbox mode (Linux)

Resource quotas remain enabled by default. They are not a filesystem or network sandbox.

On Linux, set `CRAI_ASSET_SANDBOX_MODE=required` to require the strict worker boundary before any child process starts:

- Landlock ABI v5 is required (Linux 6.10 or a kernel with the equivalent Landlock ABI backport). The worker fails closed if the kernel does not support the requested filesystem rights or any configured grant cannot be resolved.
- Strict mode requires every spawned worker to have an explicit working directory; an implicit Agent process working directory is rejected. Only that worker working directory is writable by default. Blender's cache is redirected into that directory rather than granting access to the user's home cache. System/runtime paths and executable search paths are read-only. Writable grants omit device-node creation, FIFO/socket creation, and device ioctl rights; executable rights are added separately for the workspace, configured program, PATH, and toolchain directories. GPU ioctl access is denied by default and can be granted only to existing DRM, NVIDIA, or `/dev/kfd` character devices listed in `CRAI_ASSET_SANDBOX_DEVICE_PATHS`. Keep this opt-in and grant only the exact nodes required because ioctl access exposes the host GPU driver interface.
- Additional project input paths can be granted read-only with `CRAI_ASSET_SANDBOX_READ_PATHS`; additional output directories can be granted read/write with `CRAI_ASSET_SANDBOX_WRITE_PATHS`. Values use the platform path-list separator. Grants are canonicalized, must exist, and filesystem root/system directories cannot be granted writable. Landlock's read-only directory profile includes the Execute right required for directory traversal, so read-grant roots must still be treated as trusted input/runtime roots.
- Landlock denies TCP bind/connect (ABI v4 network rights), and a seccomp filter denies socket creation, common socket I/O/control operations, io_uring submission, pidfd socket-descriptor duplication, and ptrace/process-vm access for the worker and descendants. The parent Asset Agent's backend connection is unaffected. The filter is compiled for Linux x86_64/aarch64; other architectures fail closed.
- Temporary-file environment variables and Blender's XDG cache path are redirected to the worker working directory in strict mode.
- Strict mode clears the inherited child environment and forwards only an explicit runtime allowlist. Ambient cloud credentials, registry tokens, SSH-agent variables, `LD_PRELOAD`, and arbitrary host environment values are not forwarded. Cargo is forced offline, npm cache and temporary files are redirected into the job workspace, and Python bytecode writes are disabled.
- Root-level workspace `.env`, `.npmrc`, `.cargo/config*`, and `.git/config` files are checked for common credential markers and URL userinfo; strict mode refuses a detected credential-bearing file. This is a heuristic, not a complete secret scanner. Do not keep secrets in a project workspace that is granted to a worker.
- Strict mode is headless-only. Interactive Blender review is rejected because GUI socket access is intentionally blocked; use resource mode for interactive review.
- Cargo registry source/cache and Rust toolchains are granted read-only from their dedicated subdirectories. The entire home directory and Cargo credential files are not granted.

Example:

```bash
export CRAI_ASSET_SANDBOX_MODE=required
export CRAI_ASSET_SANDBOX_READ_PATHS="/path/to/project-inputs"
export CRAI_ASSET_SANDBOX_WRITE_PATHS="/path/to/extra-output"
# Optional GPU access, only if these device nodes exist on the host
export CRAI_ASSET_SANDBOX_DEVICE_PATHS="/dev/dri/renderD128:/dev/nvidiactl:/dev/nvidia0:/dev/nvidia-uvm"
```

**Platform boundary:** Windows currently enforces Job Object resource limits but does not yet implement filesystem/network isolation. Setting `CRAI_ASSET_SANDBOX_MODE=required` on Windows therefore fails closed and refuses to launch a worker. Do not use `resource` mode for hostile or untrusted project content when filesystem/network isolation is a requirement.

The Linux strict mode uses Landlock filesystem and TCP controls plus seccomp socket-syscall denial. It is not a container boundary: it does not provide a separate mount/PID/user namespace, and it does not prevent every possible kernel attack. Validate it on the deployment kernel and with the exact Blender/toolchain workload before production rollout.
