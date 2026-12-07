# Windows Process Isolation Status

Updated: 2026-12-07

CRAI's supported execution platform is Windows 10/11 x64. The product uses Windows-native process isolation and resource controls only.

## Current production worker boundary

- Asset Agent workers are created suspended and assigned to a Windows Job Object before resume.
- Job Objects enforce configured CPU and memory ceilings and terminate descendants when the job is closed or cancelled.
- Backend Toolchain execution fails closed if Job Object creation, configuration, assignment, or resume fails, even when optional CPU/memory quotas are unset. A suspended child is terminated rather than resumed outside the Job Object.
- Job Objects are not a filesystem or network sandbox.
- AppContainer worker launch is not integrated into the production Asset Agent execution path. Do not enable `CRAI_ASSET_SANDBOX_MODE=required` until the production launcher applies and verifies an AppContainer/restricted token for every worker type.

## Production AppContainer integration gate (2026-12-07)

The current Asset Agent launch path uses Tokio `Command` and Windows
`CREATE_SUSPENDED`, then assigns the process to a Job Object and resumes it.
That guarantees the Job Object is assigned before worker code runs, but Tokio's
public `Command` API does not expose the Windows
`STARTUPINFOEX/PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` attribute needed
to create the child directly as an AppContainer process.

Do not work around this by launching an unrestricted helper, granting broad
ACLs to the whole user profile, or setting environment variables and calling
them a sandbox. A production launcher must create the actual worker with the
AppContainer security capabilities attribute, verify `TokenIsAppContainer`
while the child is still suspended, assign it to the same finite Job Object,
apply least-privilege per-job filesystem ACLs, and only then resume its primary
thread. It must also preserve the existing cancellation, output-pipe, child
process, and resource-limit semantics.

The current implementation has not crossed this gate. `CRAI_ASSET_SANDBOX_MODE=required`
must continue to fail closed. A separate launcher executable or direct
`CreateProcessW` implementation may be evaluated, but it must be tested on
Windows before becoming the default.

## AppContainer boundary probe

A Windows-only smoke probe is available:

```powershell
.\asset-agent\scripts\Test-AppContainerBoundary.ps1 -OutputPath .\artifacts\appcontainer-probe.json
```

The probe creates or reuses a dedicated AppContainer profile, launches a suspended child with an AppContainer security capability attribute and zero additional capabilities, verifies `TokenIsAppContainer`, attempts to read a canary file whose directory ACL grants access only to the invoking user, and attempts to connect to a parent-owned loopback TCP listener. It reports file and loopback results separately; loopback denial is not full network certification.

This probe is diagnostic only. It does not change the Asset Agent worker launcher, does not prove network egress denial, and does not prove Blender/Cargo/Bevy/Python compatibility. A passing probe must never be reported as production worker isolation.

## Required production work

1. Integrate AppContainer/restricted-token creation into the single worker-launch path before any worker code executes.
2. Preserve Job Object assignment before resume and fail closed if either security boundary cannot be applied.
3. Define per-job filesystem grants for project input, toolchain binaries/libraries, temporary workspace, and output; deny unrelated user data and credential locations.
4. Define network policy separately. Start with no network capabilities and add only explicit, reviewed capabilities or brokered access.
5. Validate Blender, Cargo, Bevy, Python, npm, child processes, DLL loading, temporary files, and interactive review under the selected boundary.
6. Add hostile-child tests for denied file reads/writes, denied network access, process-tree escape, cancellation, and cleanup.
7. Run the Windows MSVC build and complete Rust test suites on the target workstation.

## Required validation

- Verify Job Object setup/assignment failure always fails closed, including when optional CPU/memory quotas are unset.
- Run the Windows-only `closing_job_guard_terminates_the_suspended_worker_process` test and confirm KILL_ON_JOB_CLOSE terminates a suspended worker after Job Object assignment.
- Verify cancellation terminates descendants and closes inherited output pipes.
- Verify CPU and memory limits with bounded child-process fixtures.
- Run Blender-to-GLB-to-Bevy E2E on Windows and record exact commit, commands, exit codes, and logs.
- Do not treat cross-target compilation or the AppContainer probe as proof of production worker enforcement.

## AppContainer loopback probe extension (2026-12-07)

The Windows diagnostic probe now verifies three distinct facts:
- the child token is an AppContainer token with zero explicit capabilities;
- the child can read and write an explicitly AppContainer-SID-ACL-granted workspace directory;
- the child cannot read a separate canary protected by the invoking user's DACL;
- a child in the same AppContainer cannot connect to a parent-owned loopback TCP listener.

The network result is intentionally named \`LOOPBACK_PROBE_ONLY_NOT_FULL_NETWORK_CERTIFICATION\`.
A loopback denial is evidence for the tested boundary, not a complete proof
against every Windows networking path. Production worker integration remains
\`NOT_IMPLEMENTED\`; strict Asset Agent mode must remain fail-closed.
