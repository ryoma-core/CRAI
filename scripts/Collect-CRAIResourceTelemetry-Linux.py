#!/usr/bin/env python3
"""Linux host collector for CRAI Resource Intelligence.

Uses only the Python standard library and Linux /proc + /sys telemetry.
Run on the OCI host (or in a container with host /proc and /sys visibility).
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import time
import urllib.error
import urllib.request
from urllib.parse import quote
from typing import Any

PROC = pathlib.Path("/proc")
SYS = pathlib.Path("/sys")


def read_cpu_counters() -> tuple[int, int]:
    fields = (PROC / "stat").read_text(encoding="ascii").splitlines()[0].split()[1:]
    values = [int(value) for value in fields]
    total = sum(values[:8])  # guest/guest_nice are already included in user/nice.
    idle = values[3] + (values[4] if len(values) > 4 else 0)
    return total, idle


def cpu_percent(before: tuple[int, int], after: tuple[int, int]) -> float | None:
    total_delta = after[0] - before[0]
    idle_delta = after[1] - before[1]
    if total_delta <= 0:
        return None
    return round(max(0.0, min(100.0, (1.0 - idle_delta / total_delta) * 100.0)), 2)


def memory_snapshot() -> tuple[float, int]:
    values: dict[str, int] = {}
    for line in (PROC / "meminfo").read_text(encoding="ascii").splitlines():
        key, raw = line.split(":", 1)
        token = raw.strip().split()[0]
        values[key] = int(token)
    total_kib = values.get("MemTotal", 0)
    available_kib = values.get("MemAvailable", values.get("MemFree", 0))
    if total_kib <= 0:
        raise RuntimeError("Linux reported invalid MemTotal")
    used_percent = (total_kib - available_kib) / total_kib * 100.0
    return round(max(0.0, min(100.0, used_percent)), 2), available_kib // 1024


def process_snapshot(names: set[str]) -> tuple[dict[int, int], int, int]:
    ticks_by_pid: dict[int, int] = {}
    rss_kib = 0
    count = 0
    for stat_path in PROC.glob("[0-9]*/stat"):
        try:
            raw = stat_path.read_text(encoding="ascii")
            closing = raw.rfind(")")
            if closing < 0:
                continue
            comm = raw[raw.find("(") + 1 : closing].lower()
            if comm not in names:
                continue
            fields = raw[closing + 1 :].split()
            # The tail starts at stat field 3 (state); utime/stime are fields 14/15.
            pid = int(stat_path.parent.name)
            ticks_by_pid[pid] = int(fields[11]) + int(fields[12])
            status = stat_path.with_name("status").read_text(encoding="ascii")
            for line in status.splitlines():
                if line.startswith("VmRSS:"):
                    rss_kib += int(line.split()[1])
                    break
            count += 1
        except (OSError, ValueError, IndexError):
            continue
    return ticks_by_pid, rss_kib, count


def disk_snapshot() -> tuple[int, int, int, int, int, int] | None:
    reads = writes = sectors_read = sectors_written = weighted_ms = in_progress = 0
    device_count = 0
    for line in (PROC / "diskstats").read_text(encoding="ascii").splitlines():
        parts = line.split()
        if len(parts) < 14:
            continue
        name = parts[2]
        if name.startswith(("loop", "ram", "zram", "sr")):
            continue
        sys_block = SYS / "block" / name
        if not sys_block.exists() or not (sys_block / "stat").exists():
            continue
        try:
            slaves = list((sys_block / "slaves").iterdir())
            if slaves:  # Avoid double-counting device-mapper aggregates and their physical devices.
                continue
        except OSError:
            pass
        fields = [int(value) for value in parts[3:]]
        device_count += 1
        reads += fields[0]
        sectors_read += fields[2]
        writes += fields[4]
        sectors_written += fields[6]
        in_progress += fields[8]
        weighted_ms += fields[10]
    if device_count == 0:
        return None
    return reads, writes, sectors_read, sectors_written, weighted_ms, in_progress


def network_snapshot() -> tuple[int, int, int] | None:
    rx_bytes = tx_bytes = link_bps = 0
    interface_count = 0
    for line in (PROC / "net" / "dev").read_text(encoding="ascii").splitlines()[2:]:
        if ":" not in line:
            continue
        interface, raw = line.split(":", 1)
        name = interface.strip()
        if name == "lo":
            continue
        fields = raw.split()
        if len(fields) < 9:
            continue
        try:
            interface_count += 1
            rx_bytes += int(fields[0])
            tx_bytes += int(fields[8])
            speed_file = SYS / "class" / "net" / name / "speed"
            if speed_file.exists():
                speed_mbps = int(speed_file.read_text(encoding="ascii").strip())
                if speed_mbps > 0:
                    link_bps += speed_mbps * 1_000_000
        except (OSError, ValueError):
            continue
    if interface_count == 0:
        return None
    return rx_bytes, tx_bytes, link_bps


def gpu_snapshot() -> tuple[float | None, int | None, int | None]:
    try:
        result = subprocess.run(
            [
                "nvidia-smi",
                "--query-gpu=utilization.gpu,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ],
            check=True,
            capture_output=True,
            text=True,
            timeout=2,
        )
    except (OSError, subprocess.SubprocessError):
        return None, None, None
    rows: list[tuple[float | None, int, int]] = []
    for line in result.stdout.splitlines():
        try:
            utilization_text, used_text, total_text = (part.strip() for part in line.split(","))
            utilization = None if utilization_text.upper() in {"N/A", "[N/A]"} else float(utilization_text)
            rows.append((utilization, int(used_text), int(total_text)))
        except (ValueError, TypeError):
            continue
    if not rows:
        return None, None, None
    utilization_values = [row[0] for row in rows if row[0] is not None]
    utilization = max(utilization_values) if utilization_values else None
    used = sum(row[1] for row in rows)
    total = sum(row[2] for row in rows)
    return utilization, used, total if total > 0 else None


def runtime_admission(api_base_url: str, token: str) -> dict[str, int | float | None]:
    result: dict[str, int | float | None] = {
        "llm_in_flight": None,
        "llm_queue_depth": None,
        "llm_queue_wait_ms": None,
        "llm_lease_duration_ms": None,
    }
    request = urllib.request.Request(
        api_base_url.rstrip("/") + "/api/runtime/status",
        headers={"x-crai-control-token": token},
        method="GET",
    )
    try:
        with urllib.request.urlopen(request, timeout=3) as response:
            payload = json.loads(response.read().decode("utf-8"))
        admission = payload.get("runtime_profile", {}).get("request_admission", {})
        for source, target in (
            ("active_requests", "llm_in_flight"),
            ("queued_requests", "llm_queue_depth"),
            ("last_queue_wait_ms", "llm_queue_wait_ms"),
            ("last_runtime_lease_duration_ms", "llm_lease_duration_ms"),
        ):
            if admission.get(source) is not None:
                result[target] = admission[source]
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        pass
    return result


def collect_sample(process_names: set[str], api_base_url: str, token: str) -> dict[str, Any]:
    cpu_before = read_cpu_counters()
    process_before = process_snapshot(process_names)
    disk_before = disk_snapshot()
    network_before = network_snapshot()
    started = time.monotonic()
    time.sleep(0.5)
    elapsed = max(0.001, time.monotonic() - started)

    cpu_after = read_cpu_counters()
    process_after = process_snapshot(process_names)
    disk_after = disk_snapshot()
    network_after = network_snapshot()

    memory_used, free_memory_mb = memory_snapshot()
    gpu_util, gpu_used, gpu_total = gpu_snapshot()
    process_ticks = sum(
        max(0, ticks - process_before[0][pid])
        for pid, ticks in process_after[0].items()
        if pid in process_before[0]
    )
    ticks_per_second = os.sysconf(os.sysconf_names["SC_CLK_TCK"])
    process_cpu = round(
        process_ticks / ticks_per_second / elapsed / max(1, os.cpu_count() or 1) * 100.0,
        2,
    ) if process_after[2] else None
    process_memory = process_after[1] // 1024 if process_after[2] else None

    if disk_before is not None and disk_after is not None:
        read_delta = max(0, disk_after[2] - disk_before[2])
        write_delta = max(0, disk_after[3] - disk_before[3])
        read_mb_s = round(read_delta * 512 / elapsed / (1024 * 1024), 3)
        write_mb_s = round(write_delta * 512 / elapsed / (1024 * 1024), 3)
        disk_queue = float(disk_after[5])
        completed_io = max(0, (disk_after[0] + disk_after[1]) - (disk_before[0] + disk_before[1]))
        weighted_delta = max(0, disk_after[4] - disk_before[4])
        disk_latency = round(weighted_delta / completed_io, 3) if completed_io > 0 else None
    else:
        read_mb_s = write_mb_s = disk_queue = disk_latency = None

    if network_before is not None and network_after is not None:
        rx_delta = max(0, network_after[0] - network_before[0])
        tx_delta = max(0, network_after[1] - network_before[1])
        network_rx = round(rx_delta / elapsed / (1024 * 1024), 3)
        network_tx = round(tx_delta / elapsed / (1024 * 1024), 3)
        link_bps = network_after[2]
        network_util = round((rx_delta + tx_delta) * 8 / elapsed / link_bps * 100.0, 2) if link_bps > 0 else None
        if network_util is not None:
            network_util = min(100.0, network_util)
    else:
        network_rx = network_tx = network_util = None

    measured_cpu = cpu_percent(cpu_before, cpu_after)
    if measured_cpu is None:
        raise RuntimeError("Linux CPU counters did not advance during the sample interval")

    llm = runtime_admission(api_base_url, token)
    sample: dict[str, Any] = {
        "cpu_percent": measured_cpu,
        "memory_percent": memory_used,
        "free_memory_mb": int(free_memory_mb),
        "gpu_memory_percent": round(gpu_used / gpu_total * 100.0, 2) if gpu_used is not None and gpu_total else None,
        "gpu_utilization_percent": gpu_util,
        "gpu_memory_used_mb": gpu_used,
        "gpu_memory_total_mb": gpu_total,
        "disk_read_mb_s": read_mb_s,
        "disk_write_mb_s": write_mb_s,
        "disk_queue_length": disk_queue,
        "disk_latency_ms": disk_latency,
        "network_rx_mb_s": network_rx,
        "network_tx_mb_s": network_tx,
        "network_utilization_percent": network_util,
        "process_cpu_percent": process_cpu,
        "process_memory_mb": process_memory,
        **llm,
        "source": "linux-resource-intelligence-collector",
    }
    return sample


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project-id", required=True)
    parser.add_argument("--api-base-url", default="http://127.0.0.1:8080")
    parser.add_argument("--interval-seconds", type=int, default=15)
    parser.add_argument("--process-names", nargs="+", default=["crai-backend", "llama-server", "llama", "blender"])
    parser.add_argument("--once", action="store_true")
    args = parser.parse_args()
    if not 5 <= args.interval_seconds <= 3600:
        parser.error("--interval-seconds must be between 5 and 3600")
    token = os.environ.get("CRAI_CONTROL_TOKEN", "")
    if not 32 <= len(token) <= 256:
        raise SystemExit("CRAI_CONTROL_TOKEN must contain 32-256 characters")
    process_names = {name.lower() for name in args.process_names}

    while True:
        sample = collect_sample(process_names, args.api_base_url, token)
        body = json.dumps(sample, separators=(",", ":")).encode("utf-8")
        request = urllib.request.Request(
            args.api_base_url.rstrip("/")
            + "/api/projects/"
            + quote(args.project_id, safe="")
            + "/resource-samples",
            data=body,
            headers={"Content-Type": "application/json", "x-crai-control-token": token},
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                result = json.loads(response.read().decode("utf-8"))
            diagnosis = result.get("diagnosis", {}).get("status", "unknown")
            print(json.dumps({
                "recorded": result.get("recorded"),
                "diagnosis": diagnosis,
                "cpu_percent": sample["cpu_percent"],
                "memory_percent": sample["memory_percent"],
                "gpu_memory_percent": sample["gpu_memory_percent"],
                "disk_queue_length": sample["disk_queue_length"],
                "network_utilization_percent": sample["network_utilization_percent"],
            }), flush=True)
        except (OSError, ValueError, urllib.error.URLError) as error:
            print(json.dumps({"recorded": False, "error": str(error)}), flush=True)
            if args.once:
                return 1
        if args.once:
            return 0
        time.sleep(args.interval_seconds)


if __name__ == "__main__":
    raise SystemExit(main())
