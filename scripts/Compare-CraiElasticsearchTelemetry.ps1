#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$BaselinePath,
    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$CandidatePath,
    [string]$OutputPath = '.\artifacts\elasticsearch-telemetry-comparison.json'
)

$ErrorActionPreference = 'Stop'

function Read-TelemetryReport([string]$Path) {
    $report = Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json
    if ($report.collector -ne 'crai-elasticsearch-telemetry' -or $null -eq $report.summary) {
        throw "Invalid or incomplete CRAI Elasticsearch telemetry report: $Path"
    }
    return $report
}

$baseline = Read-TelemetryReport $BaselinePath
$candidate = Read-TelemetryReport $CandidatePath

function Get-Rate([object]$Summary, [string]$CounterName) {
    if ([double]$Summary.elapsed_seconds -le 0) { return $null }
    $value = $Summary.$CounterName
    if ($null -eq $value) { return $null }
    return [Math]::Round(([double]$value / [double]$Summary.elapsed_seconds), 3)
}

$metrics = @(
    [pscustomobject]@{ name = 'Heap used p95 (MB)'; key = 'heap_used_mb_p95'; direction = 'lower' }
    [pscustomobject]@{ name = 'Heap used p95 (%)'; key = 'heap_used_percent_p95'; direction = 'lower' }
    [pscustomobject]@{ name = 'Elasticsearch RSS p95 (MB)'; key = 'process_rss_mb_p95'; direction = 'lower' }
    [pscustomobject]@{ name = 'Host available RAM p05 (MB)'; key = 'host_available_memory_mb_p05'; direction = 'higher' }
    [pscustomobject]@{ name = 'Disk latency p95 (ms)'; key = 'disk_latency_ms_p95'; direction = 'lower' }
    [pscustomobject]@{ name = 'Indexing operations/sec'; key = 'indexing_operations_per_second'; direction = 'higher' }
    [pscustomobject]@{ name = 'Search queries/sec'; key = 'search_queries_per_second'; direction = 'higher' }
    [pscustomobject]@{ name = 'Write rejections'; key = 'write_rejected_delta'; direction = 'lower' }
    [pscustomobject]@{ name = 'Search rejections'; key = 'search_rejected_delta'; direction = 'lower' }
)

$rows = foreach ($metric in $metrics) {
    $before = $baseline.summary.($metric.key)
    $after = $candidate.summary.($metric.key)
    $improvement = $null
    if ($null -ne $before -and $null -ne $after -and [double]$before -ne 0) {
        if ($metric.direction -eq 'lower') {
            $improvement = [Math]::Round((([double]$before - [double]$after) / [Math]::Abs([double]$before)) * 100, 2)
        } else {
            $improvement = [Math]::Round((([double]$after - [double]$before) / [Math]::Abs([double]$before)) * 100, 2)
        }
    }
    [pscustomobject]@{
        metric = $metric.name
        baseline = $before
        candidate = $after
        improvement_percent = $improvement
        preferred_direction = $metric.direction
    }
}

$baselineYoungGcRate = Get-Rate $baseline.summary 'young_gc_time_delta_ms'
$candidateYoungGcRate = Get-Rate $candidate.summary 'young_gc_time_delta_ms'
$baselineOldGcRate = Get-Rate $baseline.summary 'old_gc_time_delta_ms'
$candidateOldGcRate = Get-Rate $candidate.summary 'old_gc_time_delta_ms'

$report = [ordered]@{
    schema_version = 1
    comparison = 'crai-elasticsearch-before-after'
    baseline_report = [IO.Path]::GetFullPath($BaselinePath)
    candidate_report = [IO.Path]::GetFullPath($CandidatePath)
    baseline_started_at_utc = $baseline.started_at_utc
    candidate_started_at_utc = $candidate.started_at_utc
    gc_pause_ms_per_second = [ordered]@{
        young_baseline = $baselineYoungGcRate
        young_candidate = $candidateYoungGcRate
        old_baseline = $baselineOldGcRate
        old_candidate = $candidateOldGcRate
    }
    metrics = @($rows)
    interpretation_notes = @(
        'Positive improvement_percent means movement in the preferred direction; negative means regression.',
        'Compare runs with the same workload, duration, cache state, data volume, and machine conditions.',
        'Disk counters are host-wide and may include unrelated processes.',
        'This report is descriptive and does not declare a configuration safe or optimal automatically.'
    )
}

$fullPath = [IO.Path]::GetFullPath($OutputPath)
$parent = Split-Path -Parent $fullPath
if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
$report | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $fullPath -Encoding UTF8

$rows | Format-Table -AutoSize
Write-Host "Comparison saved: $fullPath"
