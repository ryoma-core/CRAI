# Windows Job Object and Supervisor Runtime Acceptance

## Job Object quota tests

The Asset Agent's Windows-only tests now cover:

- Kernel enforcement of an active-process ceiling: start a suspended PowerShell process, assign a one-process Job Object before resume, attempt a child process, then query `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION` and require exactly one active process.
- Job-memory enforcement: start a suspended PowerShell allocation probe, attach it to a Job Object with a bounded 256 MiB job-memory ceiling, attempt a larger allocation, and require the worker to terminate rather than continue.
- Existing configuration checks verify finite CPU hard-cap, memory, and active-process limits are present in the Job Object and survive interactive-process preservation.
- Existing lifecycle tests verify Job Object closure terminates the contained worker.

The memory and process-limit probes are Windows-only. They have not been executed on the paired Windows workstation in this implementation session. The CPU saturation probe has been added but has not yet been executed on the paired Windows workstation. Its timing tolerance and behavior must be reviewed on the target host.

## Supervisor and ACL recovery

`asset-agent/scripts/Test-AppContainerSupervisorLifecycle.ps1` covers normal and abnormal worker exit, timeout/process-tree cleanup, supervisor Job Object termination, abandoned journal recovery, concurrent ACL isolation, AppContainer profile cleanup, and exact restoration of the original ACL descriptors.

Run this acceptance on the target Windows workstation with an isolated disposable workspace. The script changes ACLs and creates an AppContainer profile as part of its test, so do not point it at a production project root.

## Interpretation

A Job Object enforces process-tree and resource limits; it is not by itself a filesystem or network sandbox. A passing lifecycle probe is not proof of live Blender compatibility or complete network isolation. Preserve the generated report and verify every cleanup field before accepting the Windows boundary.
