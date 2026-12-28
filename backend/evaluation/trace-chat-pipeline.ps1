[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [string]$ElasticsearchUrl = 'http://127.0.0.1:9200',
    [string]$BackendLogPath = 'D:\RYOMA-AI\runtime\crai-backend.log',
    [string]$BackendErrorLogPath = 'D:\RYOMA-AI\runtime\crai-backend-error.log',
    [ValidateRange(30,1800)][int]$TimeoutSeconds = 900,
    [ValidateRange(1,10)][int]$SampleIntervalSeconds = 2,
    [string]$OutputDirectory = 'D:\RYOMA-AI\runtime\chat-traces'
)

$ErrorActionPreference = 'Stop'
$BaseUrl = $BaseUrl.TrimEnd('/')
$ElasticsearchUrl = $ElasticsearchUrl.TrimEnd('/')
$IndexPrefix = if ($env:CRAI_ELASTICSEARCH_INDEX_PREFIX) { $env:CRAI_ELASTICSEARCH_INDEX_PREFIX } else { 'crai-workspace-v1' }
$IndexKinds = @('documents','evidence','problems','agent-results','reasoning','relationships','metadata')
$StartedAt = Get-Date
$Deadline = $StartedAt.AddSeconds($TimeoutSeconds)
$Samples = [System.Collections.Generic.List[object]]::new()
$RelevantLogLines = [System.Collections.Generic.List[string]]::new()
$PerfLine = $null
$ParentExecutionId = $null
$LogOffsets = @{}

function Get-HttpJson {
    param([string]$Uri, [int]$Timeout = 15)
    try {
        return Invoke-RestMethod -Method Get -Uri $Uri -TimeoutSec $Timeout
    }
    catch {
        return [ordered]@{ _request_error = $_.Exception.Message; _uri = $Uri }
    }
}

function Get-WorkspaceCounts {
    $counts = [ordered]@{}
    foreach ($kind in $IndexKinds) {
        $uri = "$ElasticsearchUrl/$IndexPrefix-$kind/_count"
        try {
            $result = Invoke-RestMethod -Method Get -Uri $uri -TimeoutSec 5
            $counts[$kind] = [int64]$result.count
        }
        catch {
            $counts[$kind] = $null
        }
    }
    return $counts
}

function Get-ChangedLogLines {
    param([Parameter(Mandatory)][string]$Path)

    if (-not (Test-Path -LiteralPath $Path)) {
        return @()
    }

    $stream = $null
    $reader = $null

    try {
        $stream = [System.IO.File]::Open(
            $Path,
            [System.IO.FileMode]::Open,
            [System.IO.FileAccess]::Read,
            ([System.IO.FileShare]::ReadWrite -bor [System.IO.FileShare]::Delete)
        )

        $offset = [int64]0
        if ($LogOffsets.ContainsKey($Path)) {
            $offset = [int64]$LogOffsets[$Path]
        }
        if ($stream.Length -lt $offset) {
            $offset = 0
        }

        [void]$stream.Seek($offset, [System.IO.SeekOrigin]::Begin)
        $reader = [System.IO.StreamReader]::new(
            $stream,
            [System.Text.Encoding]::UTF8,
            $true,
            4096,
            $true
        )
        $content = $reader.ReadToEnd()
        $LogOffsets[$Path] = $stream.Position

        if ([string]::IsNullOrEmpty($content)) {
            return @()
        }

        return @(
            $content -split '[\r\n]+' |
                Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
        )
    }
    finally {
        if ($null -ne $reader) { $reader.Dispose() }
        if ($null -ne $stream) { $stream.Dispose() }
    }
}

Write-Host ''
Write-Host 'CRAI Chat Pipeline Trace' -ForegroundColor Cyan
Write-Host "Backend:       $BaseUrl"
Write-Host "Elasticsearch: $ElasticsearchUrl"
Write-Host "Backend stdout: $BackendLogPath"
Write-Host "Backend stderr: $BackendErrorLogPath"
Write-Host ''

$health = Get-HttpJson "$BaseUrl/health"
if ($health._request_error) {
    throw "Backend health check failed: $($health._request_error)"
}

$initial = [ordered]@{
    health = $health
    knowledge_index = Get-HttpJson "$BaseUrl/api/knowledge/index/status"
    navigation = Get-HttpJson "$BaseUrl/api/navigation/status"
    embedding = Get-HttpJson "$BaseUrl/api/embedding/status"
    elasticsearch_cluster = Get-HttpJson "$ElasticsearchUrl/_cluster/health"
    workspace_counts = Get-WorkspaceCounts
}

foreach ($path in @($BackendLogPath, $BackendErrorLogPath)) {
    if (Test-Path -LiteralPath $path) {
        $LogOffsets[$path] = (Get-Item -LiteralPath $path).Length
    }
}

Write-Host 'Preflight snapshot collected.' -ForegroundColor Green
Write-Host 'Now submit exactly ONE normal question in the CRAI UI.'
Write-Host 'Do not restart CRAI or submit another question until this script finishes.'
Write-Host 'Waiting for CRAI_CHAT_PERF completion record...' -ForegroundColor Yellow
Write-Host ''

while ((Get-Date) -lt $Deadline -and -not $PerfLine) {
    foreach ($path in @($BackendLogPath, $BackendErrorLogPath)) {
      foreach ($line in (Get-ChangedLogLines -Path $path)) {
        if ($RelevantLogLines.Count -lt 500 -and
            $line -match 'CRAI_CHAT_PERF|CRAI_CHAT_REVIEW|CRAI_CHAT_GATE|Cognitive Workspace|Knowledge|Retrieval|Answer Gate|verification|generation|navigation') {
            $RelevantLogLines.Add($line)
        }
        if ($line -match 'CRAI_CHAT_PERF\s+request_id=([^\s]+)') {
            $PerfLine = $line
            $ParentExecutionId = $Matches[1]
            break
        }
      }
    }

    $Samples.Add([ordered]@{
        timestamp = (Get-Date).ToString('o')
        workspace_counts = Get-WorkspaceCounts
    })

    if (-not $PerfLine) {
        Write-Progress -Activity 'Tracing CRAI chat pipeline' -Status 'Waiting for the request completion log' -PercentComplete 0
        Start-Sleep -Seconds $SampleIntervalSeconds
    }
}
Write-Progress -Activity 'Tracing CRAI chat pipeline' -Completed

if (-not $PerfLine) {
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    $failureReport = [ordered]@{
        schema = 'crai-chat-pipeline-trace/v2'
        status = 'timed_out_waiting_for_perf_record'
        started_at = $StartedAt.ToString('o')
        completed_at = (Get-Date).ToString('o')
        backend_log_path = $BackendLogPath
        backend_error_log_path = $BackendErrorLogPath
        preflight = $initial
        workspace_samples = @($Samples)
        relevant_backend_log_lines = @($RelevantLogLines)
        note = 'Both stdout and stderr were monitored. No CRAI_CHAT_PERF completion record was observed.'
    }
    $failurePath = Join-Path $OutputDirectory ('chat-trace-failure-{0}.json' -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
    $failureReport | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $failurePath -Encoding UTF8
    throw "Timed out after $TimeoutSeconds seconds without CRAI_CHAT_PERF. Diagnostic report: $failurePath"
}

Write-Host "Detected Parent Execution: $ParentExecutionId" -ForegroundColor Green
Write-Host 'Fetching persisted execution trace...' -ForegroundColor Cyan

$trace = Get-HttpJson "$BaseUrl/api/executions/$([uri]::EscapeDataString($ParentExecutionId))" 30
$finalCounts = Get-WorkspaceCounts

$traceSummary = $null
if (-not $trace._request_error) {
    $traceSummary = [ordered]@{
        parent_execution_id = $trace.parent_execution_id
        integrity = $trace.integrity
        query_executions = @($trace.query_executions | ForEach-Object {
            [ordered]@{
                query_execution_id = $_.query_execution_id
                status = $_.status
                query = $_.query
                retrieval_runs = $_.retrieval_runs
                navigation_traces = $_.navigation_traces
                evidence_envelope = $_.evidence_envelope
            }
        })
        retrieval_runs = $trace.retrieval_runs
        navigation_traces = $trace.navigation_traces
        agent_runs = $trace.agent_runs
    }
}

$report = [ordered]@{
    schema = 'crai-chat-pipeline-trace/v1'
    started_at = $StartedAt.ToString('o')
    completed_at = (Get-Date).ToString('o')
    backend_url = $BaseUrl
    elasticsearch_url = $ElasticsearchUrl
    backend_log_path = $BackendLogPath
    backend_error_log_path = $BackendErrorLogPath
    parent_execution_id = $ParentExecutionId
    performance_log = $PerfLine
    preflight = $initial
    workspace_samples = @($Samples)
    workspace_counts_after = $finalCounts
    execution_trace = $traceSummary
    execution_trace_error = if ($trace._request_error) { $trace._request_error } else { $null }
    relevant_backend_log_lines = @($RelevantLogLines)
}

New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$fileName = 'chat-trace-{0}-{1}.json' -f (Get-Date -Format 'yyyyMMdd-HHmmss'), $ParentExecutionId
$reportPath = Join-Path $OutputDirectory $fileName
$report | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $reportPath -Encoding UTF8

Write-Host ''
Write-Host '=== CHAT PIPELINE RESULT ===' -ForegroundColor Cyan
Write-Host $PerfLine
if ($traceSummary) {
    Write-Host ("Query executions: {0}" -f @($traceSummary.query_executions).Count)
    Write-Host ("Retrieval runs:   {0}" -f @($traceSummary.retrieval_runs).Count)
    Write-Host ("Navigation traces:{0}" -f @($traceSummary.navigation_traces).Count)
    if ($traceSummary.integrity) {
        Write-Host ("Trace integrity:  {0}" -f $traceSummary.integrity.status)
        Write-Host ("Trace violations: {0}" -f $traceSummary.integrity.violation_count)
    }
}
else {
    Write-Host "Execution trace could not be fetched: $($report.execution_trace_error)" -ForegroundColor Yellow
}
Write-Host ''
Write-Host "Full report: $reportPath" -ForegroundColor Green
Write-Host 'This script observes one real UI request. It does not send a chat request, mutate Knowledge, or delete Elasticsearch data.'
