# Windows Process Isolation Status

Updated: 2026-12-07

CRAI's supported execution platform is Windows 10/11 x64. Asset Agent isolation uses Windows-native process and security APIs.

## Current implementation status

### Resource and process-tree boundary

- Existing Asset Agent worker launches use CREATE_SUSPENDED, then assign the child to a configured Windows Job Object before resume.
- Job Objects enforce the configured CPU/memory ceilings and active-process limit.
- Job handles use JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE; cancellation and supervisor termination are expected to terminate the contained process tree.
- Job Objects alone do not provide filesystem or network isolation.

### AppContainer boundary for background Blender jobs

The strict background Blender path is now connected to a per-job AppContainer supervisor:

1. The Agent builds a bounded worker specification containing an absolute Blender executable, explicit argument vector, working directory, manifest, and validated read paths.
2. The Agent starts the trusted Windows PowerShell supervisor with CREATE_SUSPENDED, assigns it to the existing finite Job Object, and only then resumes it.
3. The supervisor creates a unique AppContainer profile with CreateAppContainerProfile and derives its SID.
4. Before changing any DACL, the supervisor persists the complete ACL target path list (project root, declared source file and parent chain, workspace tree, and approved extension trees), per-job profile identity, AppContainer SID, and supervisor PID/start time to a protected, flushed recovery journal under %LOCALAPPDATA%\CRAI\AssetAgent\AclRecovery. The journal is written before profile creation; the SID is durably recorded before the first ACE is granted.
5. It grants read-only access to the Asset Project root, the manifest-declared `source_blend` (including its parent traversal chain), and approved Blender extension paths. Existing extension directories receive read/list/traverse rights, while existing files receive read-only ACEs. The supervisor does not rewrite protected Windows/Program Files runtime ACLs: it verifies that the Blender executable and runtime directory already grant inheritable Read/Execute to `ALL APPLICATION PACKAGES`, otherwise it fails closed. Modify access is limited to the current job workspace, including pre-existing files and nested directories. Newly created workspace objects inherit the job grant and are recursively cleaned during recovery.
6. It creates the real Blender process with CreateProcessW, STARTUPINFOEX, and PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES. No network capabilities are added.
7. While Blender is still suspended, the supervisor verifies TokenIsAppContainer, TokenIsRestricted, and that TokenAppContainerSid exactly matches the per-job SID; it then creates a per-worker kill-on-close Job Object, assigns the process, and verifies membership.
8. Only after those checks does it resume the worker's primary thread.
9. Per-directory named mutexes serialize ACL read/modify/write across concurrent jobs and Windows sessions. Normal exit, abnormal exit, and timeout remove only this job's unique AppContainer SID ACE, preserving concurrent workers' grants, then delete the per-job AppContainer profile. Legacy schema-1 snapshot journals remain readable. Startup recovery first checks for a live legacy PowerShell supervisor, then derives the profile SID and removes only that SID ACE instead of replaying the full DACL snapshot, preserving concurrent workers' grants. Timeout terminates the worker Job Object, including descendants.
10. If the supervisor or Agent is forcibly terminated, Job Object closure terminates the worker tree. The next Agent startup runs journal recovery before processing commands; it skips journals whose recorded supervisor PID/start time still identifies a live supervisor, and otherwise removes the recorded SID ACEs and AppContainer profile before deleting the journal.

The supervisor is currently a Win32 CreateProcessW implementation hosted by the trusted Windows PowerShell process using embedded C# P/Invoke. It is not yet a standalone native executable.

### Strict-mode scope

CRAI_ASSET_SANDBOX_MODE=required (or strict) currently supports background Blender asset-generation jobs only.

The generic Tokio/std launchers continue to reject required mode. This deliberately keeps Cargo/npm/Python toolchain jobs, Bevy checks, Blender version probes, and interactive Blender review fail-closed rather than silently running without AppContainer isolation. Interactive desktop Blender is not currently supported inside this AppContainer worker path.

The supervisor's explicit environment block excludes general Agent credentials and unrelated user environment variables. It passes only the Windows runtime variables, a bounded PATH, the manifest/read-path metadata, and validated Blender extension variables. The worker's LOCALAPPDATA, TEMP, and TMP point to the AppContainer's private profile directory obtained through GetAppContainerFolderPath, not the shared job workspace.

## Validation scripts

Diagnostic boundary probe:

~~~powershell
.\asset-agent\scripts\Test-AppContainerBoundary.ps1 -OutputPath .\artifacts\appcontainer-probe.json
~~~

This checks AppContainer/restricted-token state, allowed workspace read/write, denial of a private canary, Job Object assignment, and a loopback TCP probe. Loopback denial is not full network-egress certification.

Supervisor lifecycle acceptance:

~~~powershell
.\asset-agent\scripts\Test-AppContainerSupervisorLifecycle.ps1
~~~

This exercises the actual supervisor with disposable worker processes and verifies:
- normal worker exit and profile cleanup;
- non-zero worker exit propagation and profile cleanup;
- timeout termination and process-tree cleanup;
- forced supervisor Job Object termination;
- recovery of the persisted SID/ACL journal, including concurrent ACL preservation;
- exact restoration of the original workspace, project-source, and extension ACLs;
- read access to pre-existing nested workspace files and approved Blender extension files;
- read-only access to a declared project-local source .blend file and its parent traversal chain;
- denial of writes to the Asset Project root and read-only extension paths;
- preservation of live supervisor journals and recovery of stale journals;
- AppContainer-private LOCALAPPDATA, APPDATA, USERPROFILE, HOME, TEMP, and TMP mappings, with actual writes into private APPDATA and TEMP; bounded PATH and COMSPEC restricted to the worker directory and Windows runtime.

The acceptance script is wired into the twelve-domain runner with:

~~~powershell
.\backend\evaluation\Invoke-TwelveDomainAcceptance.ps1 -RunAppContainerProbe -RunAppContainerSupervisorLifecycle
~~~

## Remaining gates

1. Run PowerShell syntax validation, Asset Agent Rust format/tests/release build, and the lifecycle acceptance on the target Windows 11/MSVC workstation.
2. Run a real approved Blender static-prop and humanoid job in a disposable Asset Project with CRAI_ASSET_SANDBOX_MODE=required.
3. Verify the Blender installation and configured add-ons load correctly with the sanitized environment and read-only ACL grants.
4. Verify generated GLB, preview, QA report, and Blender log output; re-import the exact GLB into Bevy.
5. Add explicit outbound network-egress tests beyond loopback. The current no-capability profile is intended to deny network access, but this has not yet been certified across all Windows networking paths.
6. Extend the AppContainer supervisor contract to Cargo/npm/Python toolchain jobs and Bevy checks before claiming required mode covers every worker type.
7. Decide whether interactive Blender review should use a separate desktop-compatible restricted-token design or remain unsupported in strict mode.
8. Add remaining fault injection for ACL restore failure, profile deletion failure, and nested Job Object assignment failure. The lifecycle acceptance now verifies malformed JSON journals fail closed without deletion and launches two concurrent startup-recovery processes against the same stale journal to verify mutex serialization, exact DACL restoration, profile cleanup, and journal cleanup.
9. Record exact Git HEAD, PowerShell version, Windows build, commands, exit codes, logs, and acceptance JSON.

## Security invariants

- Never resume a worker unless AppContainer token, restricted-token state, and per-worker Job Object assignment have all been verified.
- Never grant Modify access to the entire Asset Project root or the user's whole profile.
- Never add internetClient, privateNetworkClientServer, or other network capabilities implicitly.
- Never remove a recovery journal until all recorded DACL restorations and AppContainer profile cleanup succeed.
- If recovery fails at Agent startup, do not accept new work.
- Generic worker launchers must continue to fail closed in required mode until each job type is routed through an equally verified boundary.

## Historical design note

The earlier design gate proposed a separate native supervisor executable because Tokio's public Command API cannot attach STARTUPINFOEX/SECURITY_CAPABILITIES to process creation. The current implementation uses a trusted PowerShell-hosted Win32 supervisor instead. This removes the AppContainer creation limitation for background Blender jobs without pretending that the generic Tokio child-process contract has been migrated.

## Remaining Windows verification

The disposable end-to-end entry point is `scripts/Test-CraiAssetPipelineE2E.ps1`. It requires an online paired Agent, an Asset Project linked to a Bevy package with an existing `Cargo.lock`, a control token, and explicit `-ConfirmAssetPipelineExecution`. It creates and approves one `asset_pipeline_e2e` job, then verifies Blender output, independent GLB validation, and the Bevy reload report. Use only a disposable linked Asset Project; generated artifacts remain available for inspection.
