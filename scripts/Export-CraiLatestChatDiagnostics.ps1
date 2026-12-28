[CmdletBinding()]
param(
    [string]$TraceDirectory = 'D:\RYOMA-AI\runtime\chat-traces',
    [string]$AgentRuntimeDirectory = (Join-Path $env:LOCALAPPDATA 'CRAI\agent-runtimes'),
    [string]$OutputDirectory = '.\artifacts\chat-diagnostics',
    [ValidateRange(1,20)][int]$TraceCount = 3,
    [ValidateRange(100,10000)][int]$LogTailLines = 2000
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-JsonValue {
    param([object]$InputObject, [string[]]$CandidateNames)
    if ($null -eq $InputObject) { return $null }
    foreach ($name in $CandidateNames) {
        $property = $InputObject.PSObject.Properties[$name]
        if ($null -ne $property -and $null -ne $property.Value) { return $property.Value }
    }
    return $null
}

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$destination = [IO.Path]::GetFullPath((Join-Path $OutputDirectory $stamp))
New-Item -ItemType Directory -Path $destination -Force | Out-Null

$traceFiles = @()
if (Test-Path -LiteralPath $TraceDirectory -PathType Container) {
    $traceFiles = @(Get-ChildItem -LiteralPath $TraceDirectory -File -Filter '*.json' |
        Sort-Object LastWriteTimeUtc -Descending |
        Select-Object -First $TraceCount)
}
$traceSummaries = [Collections.Generic.List[object]]::new()
$copiedTraces = [Collections.Generic.List[string]]::new()

foreach ($file in $traceFiles) {
    $target = Join-Path $destination $file.Name
    Copy-Item -LiteralPath $file.FullName -Destination $target -Force
    $copiedTraces.Add($target)
    try {
        $doc = Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json -ErrorAction Stop
        $traceSummaries.Add([pscustomobject]@{
            file = $file.Name
            last_write_time = $file.LastWriteTime.ToString('o')
            request_id = Get-JsonValue $doc @('request_id','requestId','id')
            total_ms = Get-JsonValue $doc @('total_ms','totalMs','elapsed_ms','duration_ms')
            retrieval_ms = Get-JsonValue $doc @('retrieval_ms','retrievalMs')
            generation_ms = Get-JsonValue $doc @('generation_ms','generationMs')
            prefill_ms = Get-JsonValue $doc @('prefill_ms','prefillMs')
            decode_ms = Get-JsonValue $doc @('decode_ms','decodeMs')
            reviewer_calls = Get-JsonValue $doc @('reviewer_calls','reviewerCalls')
            reviewer_http_ms = Get-JsonValue $doc @('reviewer_http_ms','reviewerHttpMs')
            auxiliary_llm_calls = Get-JsonValue $doc @('auxiliary_llm_calls','auxiliaryLlmCalls')
            prompt_tokens = Get-JsonValue $doc @('prompt_tokens','promptTokens')
            completion_tokens = Get-JsonValue $doc @('completion_tokens','completionTokens')
            source_path = $file.FullName
        })
    } catch {
        $traceSummaries.Add([pscustomobject]@{
            file = $file.Name
            last_write_time = $file.LastWriteTime.ToString('o')
            parse_error = $_.Exception.Message
            source_path = $file.FullName
        })
    }
}

$logFiles = @()
if (Test-Path -LiteralPath $AgentRuntimeDirectory -PathType Container) {
    $logFiles = @(Get-ChildItem -LiteralPath $AgentRuntimeDirectory -File |
        Where-Object { $_.Extension -in @('.log','.txt') } |
        Sort-Object LastWriteTimeUtc -Descending)
}
$logMatches = [Collections.Generic.List[object]]::new()
$logCopies = [Collections.Generic.List[string]]::new()
$pattern = 'CRAI_AUXILIARY_STAGE|CRAI_.*REVIEW|reviewer_|Answer Gate|answer_gate|timeout|timed out|error|exception|failed|fallback|independent'
foreach ($log in $logFiles) {
    $target = Join-Path $destination $log.Name
    Copy-Item -LiteralPath $log.FullName -Destination $target -Force
    $logCopies.Add($target)
    $tail = @(Get-Content -LiteralPath $log.FullName -Tail $LogTailLines -ErrorAction SilentlyContinue)
    $matches = @($tail | Select-String -Pattern $pattern -CaseSensitive:$false)
    foreach ($match in ($matches | Select-Object -Last 500)) {
        $logMatches.Add([pscustomobject]@{
            file = $log.Name
            line_number = $match.LineNumber
            text = $match.Line.Trim()
        })
    }
}

$manifestPath = Join-Path $AgentRuntimeDirectory 'runtimes.json'
$manifestSummary = $null
if (Test-Path -LiteralPath $manifestPath -PathType Leaf) {
    try {
        $manifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
        $manifestSummary = [pscustomobject]@{
            started_at = $manifest.StartedAt
            context_size = $manifest.ContextSize
            gpu_layers = $manifest.GpuLayers
            runtimes = @($manifest.Runtimes | ForEach-Object {
                [pscustomobject]@{
                    role = $_.Role
                    url = $_.Url
                    port = $_.Port
                    model_alias = $_.Model
                    process_id = $_.ProcessId
                    model_path = $_.ModelPath
                }
            })
            model_sha256_present = [bool]$manifest.ModelSha256
        }
    } catch {
        $manifestSummary = [pscustomobject]@{ parse_error = $_.Exception.Message }
    }
}

$report = [ordered]@{
    generated_at = (Get-Date).ToString('o')
    trace_directory = $TraceDirectory
    agent_runtime_directory = $AgentRuntimeDirectory
    traces_found = $traceFiles.Count
    traces = @($traceSummaries)
    runtime_logs_found = $logFiles.Count
    runtime_log_matches = @($logMatches)
    runtime_manifest = $manifestSummary
    copied_trace_files = @($copiedTraces | ForEach-Object { Split-Path $_ -Leaf })
    copied_runtime_logs = @($logCopies | ForEach-Object { Split-Path $_ -Leaf })
    note = 'Trace JSON and runtime logs are copied verbatim into this bundle. Review for secrets or sensitive prompts before sharing.'
}
$reportPath = Join-Path $destination 'diagnostics-summary.json'
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $reportPath -Encoding UTF8

$summaryPath = Join-Path $destination 'README.txt'
@(
    'CRAI Chat Diagnostics Bundle'
    "Generated: $($report.generated_at)"
    "Trace directory: $TraceDirectory"
    "Trace files copied: $($traceFiles.Count)"
    "Runtime log files copied: $($logFiles.Count)"
    "Runtime log matches: $($logMatches.Count)"
    "Runtime manifest present: $(Test-Path -LiteralPath $manifestPath -PathType Leaf)"
    ''
    'Files:'
    (Get-ChildItem -LiteralPath $destination -File | ForEach-Object { ' - ' + $_.Name })
    ''
    'Inspect diagnostics-summary.json first. Trace JSON and logs are copied verbatim.'
    'Review and redact sensitive prompts, paths, tokens, and identifiers before sharing.'
) | Set-Content -LiteralPath $summaryPath -Encoding UTF8

Write-Host 'CRAI diagnostics bundle created.' -ForegroundColor Green
Write-Host "Bundle: $destination"
Write-Host "Summary: $reportPath"
Write-Host "Traces copied: $($traceFiles.Count); runtime logs copied: $($logFiles.Count); matching log lines: $($logMatches.Count)"
if ($traceFiles.Count -eq 0) {
    Write-Warning "No trace JSON files found under $TraceDirectory. Check the trace directory path."
}
