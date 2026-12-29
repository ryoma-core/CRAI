#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$CraiHome = $(if ($env:CRAI_HOME) { $env:CRAI_HOME } else { 'C:\RYOMA-AI' }),
    [string]$OutputPath = ''
)
$ErrorActionPreference = 'Stop'
# Windows may resolve the Microsoft Store execution alias before a real Python
# installation. Probe every discovered interpreter and select one that can import
# sqlite3; never treat the WindowsApps stub as a usable Python runtime.
$pythonCandidates = @()
foreach ($command in @(Get-Command python -All -ErrorAction SilentlyContinue)) {
    if ($command.Source -and $command.Source -notmatch '\\Microsoft\\WindowsApps\\') {
        $pythonCandidates += [pscustomobject]@{ Executable = $command.Source; Prefix = @() }
    }
}
foreach ($command in @(Get-Command py -All -ErrorAction SilentlyContinue)) {
    if ($command.Source) {
        $pythonCandidates += [pscustomobject]@{ Executable = $command.Source; Prefix = @('-3') }
    }
}
$python = $null
foreach ($candidate in $pythonCandidates) {
    try {
        & $candidate.Executable @($candidate.Prefix) -B -c 'import sqlite3, sys; print(sys.version)' *> $null
        if ($LASTEXITCODE -eq 0) { $python = $candidate; break }
    } catch { }
}
if (-not $python) {
    throw 'No usable Python 3 interpreter with the standard sqlite3 module was found. Checked installed Python commands and the Python launcher.'
}
$data = Join-Path $CraiHome 'Data'
$userDb = Join-Path $data 'crai_user.db'
$agentDb = Join-Path $data 'crai_agent.db'
foreach ($path in @($userDb, $agentDb)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "SQLite database not found: $path" }
}
if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $diagnostics = Join-Path $CraiHome 'runtime\diagnostics'
    New-Item -ItemType Directory -Path $diagnostics -Force | Out-Null
    $OutputPath = Join-Path $diagnostics ("sqlite-history-{0}.json" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
}
$OutputPath = [IO.Path]::GetFullPath($OutputPath)
$outputDirectory = Split-Path -Parent $OutputPath
if (-not (Test-Path -LiteralPath $outputDirectory -PathType Container)) {
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
}
$pythonSource = @'
import json, sqlite3, sys
from pathlib import Path
def open_readonly(path):
    db = sqlite3.connect(Path(path).resolve().as_uri() + "?mode=ro", uri=True, timeout=2)
    db.row_factory = sqlite3.Row
    db.execute("PRAGMA query_only=ON")
    return db
def table_names(db):
    return [r["name"] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")]
def columns(db, table):
    return [r["name"] for r in db.execute(f'PRAGMA table_info("{table}")')]
def explain(db, label, sql, params=()):
    try:
        return {"label": label, "plan": [dict(r) for r in db.execute("EXPLAIN QUERY PLAN " + sql, params).fetchall()]}
    except Exception as e:
        return {"label": label, "error": str(e)}
def inspect(path, label):
    db = open_readonly(path)
    result = {"database": label, "path": str(Path(path)), "tables": table_names(db)}
    result["pragmas"] = {}
    for key in ("journal_mode", "page_count", "page_size", "freelist_count", "user_version"):
        try: result["pragmas"][key] = db.execute("PRAGMA " + key).fetchone()[0]
        except Exception as e: result["pragmas"][key] = str(e)
    try: result["quick_check"] = [r[0] for r in db.execute("PRAGMA quick_check(1)").fetchall()]
    except Exception as e: result["quick_check"] = [str(e)]
    result["row_counts"] = {}
    for table in ("conversations", "messages", "query_executions", "retrieval_runs", "retrieval_channel_hits", "retrieval_fallbacks", "agent_runs", "agent_run_events", "native_runtime_telemetry"):
        if table in result["tables"]:
            try: result["row_counts"][table] = db.execute(f'SELECT COUNT(*) FROM "{table}"').fetchone()[0]
            except Exception as e: result["row_counts"][table] = "ERROR: " + str(e)
    result["indexes"] = {}
    for table in ("messages", "conversations", "query_executions", "retrieval_runs", "retrieval_channel_hits", "retrieval_fallbacks"):
        if table in result["tables"]:
            try:
                result["indexes"][table] = [{"name": r["name"], "unique": r["unique"], "columns": [x["name"] for x in db.execute(f'PRAGMA index_info("{r["name"]}")')]} for r in db.execute(f'PRAGMA index_list("{table}")')]
            except Exception as e: result["indexes"][table] = str(e)
    result["latest_query_executions"] = []
    if "query_executions" in result["tables"]:
        qcols = set(columns(db, "query_executions"))
        wanted = ("id", "parent_execution_id", "query_text", "status", "created_at", "completed_at", "retrieval_started_at", "retrieval_completed_at", "generation_started_at", "generation_completed_at", "review_completed_at", "backend_instance_id", "owner_instance_id", "project_id", "message_id")
        selected = [c for c in wanted if c in qcols]
        sql = "SELECT " + ", ".join('"' + c + '"' for c in selected) + ' FROM query_executions ORDER BY created_at DESC LIMIT 40'
        for row in db.execute(sql):
            item = dict(row)
            if item.get("query_text") is not None: item["query_text"] = str(item["query_text"])[:500]
            result["latest_query_executions"].append(item)
    result["latest_retrieval_runs"] = []
    if "retrieval_runs" in result["tables"]:
        rcols = set(columns(db, "retrieval_runs"))
        wanted = ("id", "parent_execution_id", "query_execution_id", "generation_id", "strategy", "top_k", "status", "created_at", "message_id", "metadata_json")
        selected = [c for c in wanted if c in rcols]
        sql = "SELECT " + ", ".join('"' + c + '"' for c in selected) + ' FROM retrieval_runs ORDER BY created_at DESC LIMIT 40'
        for row in db.execute(sql):
            item = dict(row)
            raw = item.pop("metadata_json", None)
            if raw:
                try:
                    meta = json.loads(raw)
                    channel_hits = meta.get("channel_hits") if isinstance(meta.get("channel_hits"), list) else []
                    fallback_reasons = meta.get("fallback_reasons") if isinstance(meta.get("fallback_reasons"), list) else []
                    item["metadata_summary"] = {k: meta.get(k) for k in ("schema", "strategy", "candidate_count", "knowledge_candidate_count", "final_candidate_count", "selected_count", "status", "fallback_reason", "retrieval_ms", "navigation_search_ms", "workspace_ms", "retrieval_configuration", "channels", "archive_fallback") if k in meta}
                    item["metadata_summary"]["channel_hit_count"] = len(channel_hits)
                    item["metadata_summary"]["channel_metrics"] = meta.get("channel_metrics", [])
                    item["metadata_summary"]["fallback_reasons"] = fallback_reasons
                    item["metadata_summary"]["channel_hit_channels"] = sorted({str(hit.get("channel", "unknown")) for hit in channel_hits if isinstance(hit, dict)})
                except Exception: item["metadata_parse_error"] = True
            result["latest_retrieval_runs"].append(item)
    result["latest_messages"] = []
    if "messages" in result["tables"]:
        mcols = set(columns(db, "messages"))
        selected = [c for c in ("id", "conversation_id", "role", "created_at", "evidence_envelope_json") if c in mcols]
        if selected:
            sql = "SELECT " + ", ".join('"' + c + '"' for c in selected) + ', length(content) AS content_chars FROM messages ORDER BY created_at DESC LIMIT 30'
            for row in db.execute(sql):
                item = dict(row)
                raw = item.pop("evidence_envelope_json", None)
                if raw:
                    try:
                        envelope = json.loads(raw)
                        item["evidence_envelope_keys"] = list(envelope.keys()) if isinstance(envelope, dict) else []
                    except Exception: item["evidence_envelope_parse_error"] = True
                result["latest_messages"].append(item)
    result["query_plans"] = []
    if "query_executions" in result["tables"]:
        result["query_plans"].append(explain(db, "latest_query_executions", "SELECT id, query_text, status, created_at FROM query_executions ORDER BY created_at DESC LIMIT 40"))
    if "retrieval_runs" in result["tables"]:
        result["query_plans"].append(explain(db, "retrieval_runs_by_execution", "SELECT id, strategy, top_k, status, created_at FROM retrieval_runs WHERE query_execution_id=? ORDER BY created_at", ("inspection-placeholder",)))
    if "messages" in result["tables"] and "conversation_id" in columns(db, "messages"):
        result["query_plans"].append(explain(db, "messages_by_conversation", "SELECT id, role, created_at FROM messages WHERE conversation_id=? ORDER BY created_at", ("inspection-placeholder",)))
    db.close()
    return result
report = {"generated_at": __import__("datetime").datetime.now().astimezone().isoformat(), "read_only": True, "databases": []}
for path, label in ((sys.argv[1], "user"), (sys.argv[2], "agent")):
    report["databases"].append(inspect(path, label))
with open(sys.argv[3], "w", encoding="utf-8") as f: json.dump(report, f, ensure_ascii=False, indent=2)
print(json.dumps(report, ensure_ascii=False, indent=2))
'@
$tempScript = Join-Path ([IO.Path]::GetTempPath()) ("crai-sqlite-inspect-{0}.py" -f [guid]::NewGuid().ToString('N'))
try {
    Set-Content -LiteralPath $tempScript -Value $pythonSource -Encoding UTF8
    & $python.Executable @($python.Prefix) -B $tempScript $userDb $agentDb $OutputPath
    if ($LASTEXITCODE -ne 0) { throw "SQLite inspection failed (exit code $LASTEXITCODE)." }
} finally {
    Remove-Item -LiteralPath $tempScript -Force -ErrorAction SilentlyContinue
}
Write-Host ''
Write-Host "Read-only SQLite report: $OutputPath" -ForegroundColor Green
