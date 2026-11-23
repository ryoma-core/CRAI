# Compiler Check Process Lifecycle

CRAI runs only the fixed command cargo check --locked --message-format=json. The command is executed in the registered project root with a sanitized environment, bounded stdout/stderr capture, a 120-second timeout, and a single global execution slot.

## Unix

The Cargo process is started in a new process group. Timeout, output-limit, and post-exit cleanup signal the process group, not only the Cargo leader. This prevents build scripts and proc-macro children from keeping inherited output pipes open.

## Windows

The backend creates a Win32 Job Object and configures JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE. Immediately after spawning Cargo, it assigns the Cargo process to the Job Object. When a timeout or output limit is reached, CRAI calls TerminateJobObject, then reaps Cargo. After Cargo exits normally, CRAI also terminates any remaining processes in the Job Object before joining output readers. Dropping the Job Object handle is a final kill-on-close safeguard.

If Job Object creation or assignment is unavailable, timeout/error cleanup falls back to taskkill.exe /PID <pid> /T /F while the Cargo process is still available, followed by Child::kill. This fallback is best-effort and does not provide the same descendant-lifetime guarantee as a successfully assigned Job Object. CRAI does not silently claim equivalent guarantees in this fallback mode.

## Failure and cleanup behavior

- Cargo is always waited/reaped after a forced termination attempt.
- stdout and stderr readers are joined only after process-tree cleanup.
- Captured output is bounded independently for stdout and stderr.
- Process cleanup does not roll back filesystem changes made by build scripts.
- cargo check can execute build scripts and proc-macros with the backend account privileges; the permission grant and audit trail remain required.

The Windows Job Object path and fallback path are source-level implementations. They still require Windows runtime validation with a Cargo build script that spawns a child process and holds inherited stdout/stderr handles open.
