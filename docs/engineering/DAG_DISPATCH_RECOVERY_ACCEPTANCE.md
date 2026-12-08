# OCI DAG Dispatch Crash-Recovery Acceptance

## Purpose

`backend/evaluation/test-dag-dispatch-recovery.py` exercises the production background recovery worker against a real persisted Agent Run. It kills the Backend container, forces the selected dispatch lease to expire, lets the scheduler mark it failed, makes the retry due, and verifies that a replacement lease owner resumes the same Agent Run.

## Safety requirements

This test is destructive to the selected Backend process and mutates the selected dispatch's lease/retry timestamps. Run it only in OCI staging with a disposable project task. Do not use a production Backend or a task with external side effects.

The script refuses to run unless this exact acknowledgement is present:

`CRAI_DAG_FAULT_TEST_ACK=I_UNDERSTAND_BACKEND_WILL_BE_KILLED`

The host must have Docker access, Python 3, and a host-accessible path to the Agent SQLite database. The Backend container must use that same database file through a bind mount or equivalent shared volume.

## Preconditions

1. Enable the Project DAG Scheduler for the test project.
2. Start a disposable task and let its dispatch reach `running`.
3. Wait until its Agent Run has at least one persisted role checkpoint.
4. Record the active `dispatch_id` from `agent_task_dispatches`.
5. Confirm the selected Agent Run is safe to interrupt and resume.

## Run

From the repository root on the OCI host:

```bash
export CRAI_DAG_FAULT_TEST_ACK=I_UNDERSTAND_BACKEND_WILL_BE_KILLED
export CRAI_BACKEND_CONTAINER=CRAI-Backend
export CRAI_AGENT_DB_HOST_PATH=/absolute/host/path/to/crai_agent.db
export CRAI_PROJECT_ID=<project-id>
export CRAI_DISPATCH_ID=<running-dispatch-id>
python3 backend/evaluation/test-dag-dispatch-recovery.py
```

The script always attempts to restart the Backend container if the harness exits unexpectedly.

## Pass criteria

- The Backend container was killed and restarted.
- The selected dispatch retained its original dispatch ID and Agent Run ID.
- The replacement lease epoch is greater than the original epoch.
- The lease owner changed.
- Persisted role/task checkpoint counts did not decrease.
- At most one active dispatch owner exists for the task.
- The Agent Run remains present and its update timestamp is not older than the pre-crash timestamp.

The script writes a JSON report to stdout. A pass proves the tested recovery path reclaimed and resumed the same persisted run; it does not by itself prove every Agent action is idempotent. Review the Agent Run event/checkpoint history for duplicate external side effects before accepting the system.
