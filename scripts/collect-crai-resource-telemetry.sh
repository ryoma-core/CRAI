#!/usr/bin/env bash
set -euo pipefail
PROJECT_ID=""
: "${CRAI_CONTROL_TOKEN:?Set CRAI_CONTROL_TOKEN to a 32-256 character token}"
if ((${#CRAI_CONTROL_TOKEN} < 32 || ${#CRAI_CONTROL_TOKEN} > 256)); then echo "CRAI_CONTROL_TOKEN must be 32-256 characters" >&2; exit 2; fi
API_BASE_URL="${CRAI_API_BASE_URL:-http://127.0.0.1:8080}"
INTERVAL_SECONDS="${CRAI_RESOURCE_INTERVAL_SECONDS:-15}"
ONCE=0
usage() { echo "Usage: $0 --project-id ID [--api-base-url URL] [--interval-seconds N] [--once]" >&2; }
while (($#)); do
  case "$1" in
    --project-id) PROJECT_ID="$2"; shift 2 ;;
    --api-base-url) API_BASE_URL="$2"; shift 2 ;;
    --interval-seconds) INTERVAL_SECONDS="$2"; shift 2 ;;
    --once) ONCE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage; exit 2 ;;
  esac
done
[[ -n "$PROJECT_ID" ]] || { usage; exit 2; }
: "${CRAI_CONTROL_TOKEN:?Set CRAI_CONTROL_TOKEN (32-256 characters) for the CRAI control-token header}"
((${#CRAI_CONTROL_TOKEN} >= 32 && ${#CRAI_CONTROL_TOKEN} <= 256)) || { echo "CRAI_CONTROL_TOKEN must be 32-256 characters" >&2; exit 2; }
[[ "$INTERVAL_SECONDS" =~ ^[0-9]+$ ]] && ((INTERVAL_SECONDS >= 5)) || { echo "Interval must be >= 5 seconds" >&2; exit 2; }
read_cpu() { awk '/^cpu / { idle=$5+$6; total=0; for(i=2;i<=NF;i++) total+=$i; print total, idle; exit }' /proc/stat; }
sample_once() {
  local total1 idle1 total2 idle2 cpu memory free_mb gpu_json="null"
  read -r total1 idle1 < <(read_cpu)
  sleep 1
  read -r total2 idle2 < <(read_cpu)
  local total_delta=$((total2-total1)) idle_delta=$((idle2-idle1))
  if ((total_delta > 0)); then cpu=$(awk -v t="$total_delta" -v i="$idle_delta" 'BEGIN { printf "%.2f", (t-i)*100/t }'); else cpu="0.00"; fi
  read -r memory free_mb < <(awk '/^MemTotal:/ { total=$2 } /^MemAvailable:/ { available=$2 } END { if(total<=0) exit 1; printf "%.2f %d\n",(total-available)*100/total,available/1024 }' /proc/meminfo)
  if command -v nvidia-smi >/dev/null 2>&1; then
    local gpu_line used total_gpu
    gpu_line=$(nvidia-smi --query-gpu=memory.used,memory.total --format=csv,noheader,nounits 2>/dev/null | head -n1 || true)
    if [[ "$gpu_line" =~ ^[[:space:]]*([0-9]+)[[:space:]]*,[[:space:]]*([0-9]+)[[:space:]]*$ ]]; then
      used="${BASH_REMATCH[1]}"; total_gpu="${BASH_REMATCH[2]}"
      if ((total_gpu > 0)); then gpu_json=$(awk -v u="$used" -v t="$total_gpu" 'BEGIN { printf "%.2f", u*100/t }'); fi
    fi
  fi
  local body
  body=$(printf '{"cpu_percent":%s,"memory_percent":%s,"free_memory_mb":%s,"gpu_memory_percent":%s,"source":"linux-local-collector"}' "$cpu" "$memory" "$free_mb" "$gpu_json")
  if ! curl --fail --silent --show-error --max-time 10 -X POST "${API_BASE_URL%/}/api/projects/${PROJECT_ID}/resource-samples" -H "Content-Type: application/json" -H "x-crai-control-token: ${CRAI_CONTROL_TOKEN}" --data "$body" >/dev/null; then
    return 1
  fi
  printf '[%s] CPU=%s%% RAM=%s%% Free=%sMB GPU=%s submitted\n' "$(date --iso-8601=seconds)" "$cpu" "$memory" "$free_mb" "$gpu_json"
}
while true; do
  if ! sample_once; then echo "Resource telemetry submission failed" >&2; fi
  if (( ONCE == 1 )); then break; fi
  sleep "$INTERVAL_SECONDS"
done
