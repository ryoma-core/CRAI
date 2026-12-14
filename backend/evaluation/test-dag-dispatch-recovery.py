#!/usr/bin/env python3
"""Destructive OCI staging acceptance for durable DAG dispatch recovery.

Required environment:
  CRAI_DAG_FAULT_TEST_ACK=I_UNDERSTAND_BACKEND_WILL_BE_KILLED
  CRAI_BACKEND_CONTAINER=CRAI-Backend
  CRAI_AGENT_DB_HOST_PATH=/host/path/to/crai_agent.db
  CRAI_PROJECT_ID=<project id>
  CRAI_DISPATCH_ID=<currently running dispatch id>

Run only against an isolated staging Backend and a disposable in-progress task.
The script SIGKILLs the Backend container and mutates only the selected dispatch's
lease/retry timestamps to make recovery deterministic.
"""
import json
import os
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

ACK = "I_UNDERSTAND_BACKEND_WILL_BE_KILLED"
if os.getenv("CRAI_DAG_FAULT_TEST_ACK") != ACK:
    raise SystemExit(f"Refusing to run: set CRAI_DAG_FAULT_TEST_ACK={ACK}")

container = os.getenv("CRAI_BACKEND_CONTAINER", "CRAI-Backend")
db_path = Path(os.environ["CRAI_AGENT_DB_HOST_PATH"]).expanduser().resolve()
project_id = os.environ["CRAI_PROJECT_ID"]
dispatch_id = os.environ["CRAI_DISPATCH_ID"]
wait_seconds = int(os.getenv("CRAI_DAG_RECOVERY_WAIT_SECONDS", "300"))
if not db_path.is_file():
    raise SystemExit(f"Agent database is not a host-accessible file: {db_path}")

def docker(*args, check=True):
    return subprocess.run(["docker", *args], check=check, text=True, capture_output=True)

def connect():
    connection = sqlite3.connect(str(db_path), timeout=15)
    connection.row_factory = sqlite3.Row
    connection.execute("PRAGMA busy_timeout=15000")
    return connection

def fetch_dispatch():
    with connect() as db:
        row = db.execute(
            """SELECT id,project_id,task_id,status,attempt,lease_epoch,lease_owner,
                      lease_expires_at_unix,retry_after_unix,agent_run_id,updated_at_unix
               FROM agent_task_dispatches WHERE id=? AND project_id=?""",
            (dispatch_id, project_id),
        ).fetchone()
        return dict(row) if row else None

def fetch_run(run_id):
    with connect() as db:
        row = db.execute(
            "SELECT id,status,updated_at_unix FROM agent_runs WHERE id=? AND project_id=?",
            (run_id, project_id),
        ).fetchone()
        return dict(row) if row else None

def checkpoint_counts(run_id):
    with connect() as db:
        role_states = db.execute(
            "SELECT COUNT(*) FROM agent_run_role_states WHERE run_id=? AND project_id=?",
            (run_id, project_id),
        ).fetchone()[0]
        task_states = db.execute(
            "SELECT COUNT(*) FROM agent_task_role_states WHERE run_id=? AND project_id=?",
            (run_id, project_id),
        ).fetchone()[0]
        return role_states, task_states

def task_dispatch_count(task_id):
    with connect() as db:
        return db.execute(
            "SELECT COUNT(*) FROM agent_task_dispatches WHERE project_id=? AND task_id=?",
            (project_id, task_id),
        ).fetchone()[0]

def wait_for(predicate, timeout, description):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        last = predicate()
        if last:
            return last
        time.sleep(3)
    raise RuntimeError(f"Timed out waiting for {description}; last observed={last}")

initial = fetch_dispatch()
if not initial:
    raise SystemExit("Selected dispatch was not found for this project.")
if initial["status"] != "running" or not initial["agent_run_id"]:
    raise SystemExit("Select a dispatch with status=running and a persisted agent_run_id.")
run_id = initial["agent_run_id"]
run_before = fetch_run(run_id)
if not run_before or run_before["status"] != "running":
    raise SystemExit("Selected dispatch must point to an existing running Agent Run.")
initial_counts = checkpoint_counts(run_id)
initial_dispatch_count = task_dispatch_count(initial["task_id"])
if sum(initial_counts) < 1:
    raise SystemExit("Selected Agent Run has no persisted role checkpoints yet; wait for real progress and retry.")
with connect() as db:
    enabled = db.execute(
        "SELECT enabled FROM agent_project_dag_schedulers WHERE project_id=?",
        (project_id,),
    ).fetchone()
    if not enabled or enabled[0] != 1:
        raise SystemExit("Project DAG scheduler is not enabled.")

restart_policy = docker("inspect", "-f", "{{.HostConfig.RestartPolicy.Name}}", container).stdout.strip() or "no"

report = {
    "schema_version": "crai-dag-dispatch-recovery-acceptance-v1",
    "container": container,
    "project_id": project_id,
    "dispatch_id": dispatch_id,
    "agent_run_id": run_id,
    "initial_attempt": initial["attempt"],
    "initial_lease_epoch": initial["lease_epoch"],
    "initial_lease_owner": initial["lease_owner"],
    "initial_role_checkpoint_count": initial_counts[0],
    "initial_task_checkpoint_count": initial_counts[1],
}

try:
    # Disable automatic restart temporarily so the SQLite lease can be aged
    # while the Backend process is definitely stopped.
    docker("update", "--restart=no", container)
    docker("kill", "--signal", "KILL", container)
    wait_for(
        lambda: docker("inspect", "-f", "{{.State.Running}}", container).stdout.strip() == "false",
        30,
        "Backend container stop",
    )
    now = int(time.time())
    with connect() as db:
        updated = db.execute(
            """UPDATE agent_task_dispatches
               SET lease_expires_at_unix=?,updated_at_unix=?
               WHERE id=? AND project_id=? AND status='running'
                 AND agent_run_id=? AND lease_epoch=?""",
            (now - 1, now - 1, dispatch_id, project_id, run_id, initial["lease_epoch"]),
        )
        if updated.rowcount != 1:
            raise RuntimeError("Dispatch changed while Backend was being stopped; refusing to continue.")
        db.commit()

    docker("start", container)
    report["backend_restarted"] = True

    # The scheduler first notices the expired lease and moves the dispatch to failed.
    wait_for(
        lambda: (fetch_dispatch() or {}).get("status") == "failed",
        90,
        "expired dispatch to enter failed/retry state",
    )
    now = int(time.time())
    with connect() as db:
        db.execute(
            """UPDATE agent_task_dispatches SET retry_after_unix=?
               WHERE id=? AND project_id=? AND status='failed'
                 AND agent_run_id=? AND lease_epoch=?""",
            (now - 1, dispatch_id, project_id, run_id, initial["lease_epoch"]),
        )
        db.commit()

    recovered = wait_for(
        lambda: (
            row if (row := fetch_dispatch())
            and row["lease_epoch"] > initial["lease_epoch"]
            and row["lease_owner"] != initial["lease_owner"]
            and row["agent_run_id"] == run_id
            and row["status"] in ("claimed", "running", "completed")
            else None
        ),
        wait_seconds,
        "replacement lease owner to resume the same Agent Run",
    )
    run_after = fetch_run(run_id)
    final_counts = checkpoint_counts(run_id)
    final_dispatch_count = task_dispatch_count(initial["task_id"])
    with connect() as db:
        active = db.execute(
            """SELECT COUNT(*) FROM agent_task_dispatches
               WHERE project_id=? AND task_id=? AND status IN ('claimed','running')
                 AND lease_expires_at_unix>? AND lease_expires_at_unix<9223372036854775807""",
            (project_id, initial["task_id"], int(time.time())),
        ).fetchone()[0]

    report.update({
        "recovered_status": recovered["status"],
        "recovered_attempt": recovered["attempt"],
        "recovered_lease_epoch": recovered["lease_epoch"],
        "recovered_lease_owner": recovered["lease_owner"],
        "same_agent_run_id": recovered["agent_run_id"] == run_id,
        "agent_run_status_after_recovery": run_after["status"] if run_after else None,
        "agent_run_resumed": bool(
            run_after
            and run_after["status"] in ("running", "completed", "awaiting_approval", "awaiting_user_verification")
            and run_after["updated_at_unix"] > run_before["updated_at_unix"]
        ),
        "agent_run_updated_at_after_recovery": run_after["updated_at_unix"] if run_after else None,
        "final_role_checkpoint_count": final_counts[0],
        "final_task_checkpoint_count": final_counts[1],
        "checkpoint_counts_preserved": final_counts[0] >= initial_counts[0] and final_counts[1] >= initial_counts[1],
        "active_dispatch_count_for_task": active,
        "single_active_owner": active <= 1,
        "final_dispatch_count_for_task": final_dispatch_count,
        "no_duplicate_dispatch_created": final_dispatch_count == initial_dispatch_count,
    })
    passed = (
        report["same_agent_run_id"]
        and report["checkpoint_counts_preserved"]
        and report["single_active_owner"]
        and report["no_duplicate_dispatch_created"]
        and report["agent_run_resumed"]
        and recovered["lease_epoch"] > initial["lease_epoch"]
        and recovered["lease_owner"] != initial["lease_owner"]
    )
    report["result"] = "PASS" if passed else "FAIL"
    print(json.dumps(report, indent=2))
    if not passed:
        raise SystemExit(1)
except Exception as error:
    report["result"] = "ERROR"
    report["error"] = str(error)
    print(json.dumps(report, indent=2), file=sys.stderr)
    raise
finally:
    # Never leave the staging Backend stopped because the harness itself failed.
    try:
        running = docker("inspect", "-f", "{{.State.Running}}", container, check=False)
        if running.returncode == 0 and running.stdout.strip() == "false":
            docker("start", container)
        docker("update", "--restart", restart_policy, container)
    except Exception as restart_error:
        print(f"CRITICAL: could not ensure Backend restart/policy restoration: {restart_error}", file=sys.stderr)
