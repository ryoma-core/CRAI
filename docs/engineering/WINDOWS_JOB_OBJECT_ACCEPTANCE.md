# Windows Job Object Runtime Acceptance

The Asset Agent's `windows_job` tests previously verified that configured CPU, memory, and active-process limits were present in the Job Object. The Windows-only test `job_object_rejects_a_child_when_active_process_limit_is_exceeded` now exercises kernel enforcement with a one-process Job Object:

1. Start a suspended Windows PowerShell process.
2. Assign it to a Job Object configured with `JOB_OBJECT_LIMIT_ACTIVE_PROCESS=1`.
3. Resume it only after successful Job Object assignment.
4. Have the command attempt to create a child process.
5. Query `JOBOBJECT_BASIC_ACCOUNTING_INFORMATION` and require exactly one active process.

This validates actual active-process quota enforcement, not merely the presence of a limit flag. The test is Windows-only and must run on the paired Windows workstation; Linux CI can only cross-compile the Windows target.

Memory and CPU tests currently verify configured kernel limits and retained limits during interactive-process preservation. Separate controlled memory/CPU saturation tests and supervisor-level kill/ACL recovery remain part of Windows acceptance.