# Windows Process Isolation Status

Updated: 2026-12-04

CRAI's supported execution platform is Windows 10/11 x64. The product uses Windows-native process isolation and resource controls only.

## Current Windows boundary

- Asset Agent workers are created suspended and assigned to a Windows Job Object before resume.
- Job Objects enforce configured CPU and memory ceilings and terminate descendants when the job is closed or cancelled.
- Backend Toolchain execution fails closed if Job Object creation, configuration, assignment, or resume fails, even when optional CPU/memory quotas are unset. A suspended child is terminated rather than resumed outside the Job Object.
- Job Objects are not a filesystem or network sandbox.
- AppContainer/restricted-token isolation remains future work and must be validated against Blender, Cargo, Bevy, and Python workflows before being enabled.

## Required validation

1. Run the Windows MSVC build and complete Rust test suites on the target workstation.
2. Verify Job Object setup/assignment failure always fails closed, including when optional quotas are unset.
3. Verify cancellation terminates descendants and closes inherited output pipes.
4. Verify CPU and memory limits with bounded child-process fixtures.
5. Run Blender-to-GLB-to-Bevy E2E on Windows and record exact commit, commands, exit codes, and logs.

Do not treat cross-target compilation as proof of Windows runtime enforcement.
