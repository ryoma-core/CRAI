[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$BaselineReport,
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string[]]$CandidateReports,
    [Parameter(Mandatory=$true)][ValidateRange(1,1048576)][int]$MaxVramMiB,
    [ValidateRange(0,100)][double]$AllowedP95RegressionPercent = 0,
    [string]$OutputPath = '.\artifacts\runtime-calibration.json'
)
$ErrorActionPreference = 'Stop'

function Read-CraiBenchmark([string]$Path) {
    $full = [IO.Path]::GetFullPath($Path)
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        throw "Benchmark report not found: $full"
    }
    $report = Get-Content -LiteralPath $full -Raw | ConvertFrom-Json
    foreach ($field in @('model_id','workload','summary','gpu_before','gpu_after')) {
        if ($null -eq $report.$field) { throw "Benchmark report is missing '$field': $full" }
    }
    if ($null -eq $report.summary.latency_ms.p95 -or
        $null -eq $report.summary.throughput_requests_per_second -or
        $null -eq $report.summary.error_rate) {
        throw "Benchmark report lacks required summary metrics: $full"
    }
    return $report
}

function Get-CraiMaxObservedVramMiB($Report) {
    $values = @()
    foreach ($snapshot in @($Report.gpu_before,$Report.gpu_after)) {
        if ($null -eq $snapshot -or $null -eq $snapshot.devices) { continue }
        $used = @($snapshot.devices | Where-Object { $null -ne $_.memory_used_mib } |
            ForEach-Object { [double]$_.memory_used_mib })
        if ($used.Count -gt 0) {
            $values += [double](($used | Measure-Object -Sum).Sum)
        }
    }
    if ($values.Count -eq 0) { return $null }
    return [Math]::Ceiling(($values | Measure-Object -Maximum).Maximum)
}

function Get-CraiGpuIdentity($Report) {
    $snapshot = $Report.gpu_before
    if ($null -eq $snapshot -or $null -eq $snapshot.devices) { return $null }
    $ids = @($snapshot.devices | ForEach-Object {
        if ($_.uuid) { [string]$_.uuid } else { [string]$_.name }
    } | Sort-Object)
    if ($ids.Count -eq 0) { return $null }
    return ($ids -join ';')
}

$baseline = Read-CraiBenchmark $BaselineReport
if ($baseline.summary.status -ne 'PASS') {
    throw 'Baseline must have status PASS before candidate comparison.'
}
$baselinePeak = Get-CraiMaxObservedVramMiB $baseline
if ($null -eq $baselinePeak) {
    throw 'Baseline has no usable GPU memory snapshots; refusing calibration without VRAM evidence.'
}
if ($baselinePeak -gt $MaxVramMiB) {
    throw "Baseline observed VRAM ($baselinePeak MiB) already exceeds the supplied budget ($MaxVramMiB MiB)."
}
$baselineGpu = Get-CraiGpuIdentity $baseline
if ([string]::IsNullOrWhiteSpace($baselineGpu)) {
    throw 'Baseline GPU identity is unavailable; refusing cross-hardware comparison.'
}

$accepted = [Collections.Generic.List[object]]::new()
$rejected = [Collections.Generic.List[object]]::new()
$baselineWorkload = $baseline.workload
foreach ($candidatePath in $CandidateReports) {
    $candidate = Read-CraiBenchmark $candidatePath
    $reasons = [Collections.Generic.List[string]]::new()
    if ($candidate.summary.status -ne 'PASS') { $reasons.Add('candidate_not_pass') }
    if ($candidate.model_id -ne $baseline.model_id) { $reasons.Add('model_mismatch') }
    foreach ($field in @('query_count','requests','max_tokens','concurrency')) {
        if ([string]$candidate.workload.$field -ne [string]$baselineWorkload.$field) {
            $reasons.Add("workload_mismatch:$field")
        }
    }
    if ((Get-CraiGpuIdentity $candidate) -ne $baselineGpu) { $reasons.Add('gpu_identity_mismatch') }
    $baselineCorpus = (@($baseline.requests | ForEach-Object { [string]$_.query_sha256 }) -join ';')
    $candidateCorpus = (@($candidate.requests | ForEach-Object { [string]$_.query_sha256 }) -join ';')
    if ($candidateCorpus -ne $baselineCorpus) { $reasons.Add('query_corpus_mismatch') }
    $peak = Get-CraiMaxObservedVramMiB $candidate
    if ($null -eq $peak) {
        $reasons.Add('candidate_vram_unavailable')
    } elseif ($peak -gt $MaxVramMiB) {
        $reasons.Add('vram_budget_exceeded')
    }
    if ([double]$candidate.summary.error_rate -gt [double]$baseline.summary.error_rate) {
        $reasons.Add('error_rate_regression')
    }
    $p95Limit = [double]$baseline.summary.latency_ms.p95 * (1.0 + ($AllowedP95RegressionPercent / 100.0))
    if ([double]$candidate.summary.latency_ms.p95 -gt $p95Limit) {
        $reasons.Add('p95_latency_regression')
    }

    $entry = [pscustomobject]@{
        report = [IO.Path]::GetFullPath($candidatePath)
        model_id = $candidate.model_id
        throughput_requests_per_second = [double]$candidate.summary.throughput_requests_per_second
        p95_latency_ms = [double]$candidate.summary.latency_ms.p95
        error_rate = [double]$candidate.summary.error_rate
        max_observed_vram_mib = $peak
        accepted = ($reasons.Count -eq 0)
        rejection_reasons = @($reasons.ToArray())
    }
    if ($entry.accepted) { $accepted.Add($entry) } else { $rejected.Add($entry) }
}

$winner = $null
if ($accepted.Count -gt 0) {
    $winner = $accepted | Sort-Object -Property throughput_requests_per_second -Descending | Select-Object -First 1
}
$baselineEntry = [pscustomobject]@{
    report = [IO.Path]::GetFullPath($BaselineReport)
    model_id = $baseline.model_id
    throughput_requests_per_second = [double]$baseline.summary.throughput_requests_per_second
    p95_latency_ms = [double]$baseline.summary.latency_ms.p95
    error_rate = [double]$baseline.summary.error_rate
    max_observed_vram_mib = $baselinePeak
}
$selected = if ($null -ne $winner -and
    $winner.throughput_requests_per_second -gt $baselineEntry.throughput_requests_per_second) {
    $winner
} else {
    $baselineEntry
}
$report = [ordered]@{
    schema_version = 1
    test = 'crai_runtime_calibration_comparison'
    status = 'ANALYSIS_ONLY'
    generated_at_utc = (Get-Date).ToUniversalTime().ToString('o')
    selection_policy = 'same_model_and_workload; same_gpu_identity; PASS_only; no_error_rate_regression; bounded_p95_regression; peak_vram_within_budget; maximize_throughput'
    constraints = [ordered]@{
        max_vram_mib = $MaxVramMiB
        allowed_p95_regression_percent = $AllowedP95RegressionPercent
        configuration_was_applied = $false
        automatic_runtime_reconfiguration = $false
    }
    baseline = $baselineEntry
    accepted_candidates = @($accepted.ToArray())
    rejected_candidates = @($rejected.ToArray())
    selected_candidate = $selected
    limitations = @(
        'This compares existing benchmark reports; it does not launch models or alter runtime configuration.',
        'The benchmark runner uses sequential concurrency=1. It does not select a safe multi-agent concurrency optimum.',
        'GPU snapshots are before/after samples and can miss transient VRAM peaks.',
        'The caller must ensure context size, GPU layers, MoE cache, generation parameters, driver and machine load are controlled and recorded.',
        'TTFT and actual KV allocator usage are not used because the current non-streaming path and runtime props do not provide validated values.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) {
    [IO.Path]::GetFullPath($OutputPath)
} else {
    [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath))
}
$directory = Split-Path -Parent $destination
if (-not (Test-Path -LiteralPath $directory)) {
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
}
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Runtime calibration comparison: ANALYSIS_ONLY"
Write-Host "Selected: $($selected.report)"
Write-Host "Configuration applied: false"
Write-Host "Report: $destination"
