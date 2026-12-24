param(
    [string]$BackendUrl = "http://127.0.0.1:8080",
    [string]$RuntimeUrl = "http://127.0.0.1:8081",
    [Parameter(Mandatory = $true)][string]$DatasetFile,
    [string]$OutputDirectory = ".\korean-runtime-evaluations",
    [ValidateRange(1, 8192)][int]$MaxTokens = 2048,
    [ValidateRange(1, 600)][int]$TimeoutSec = 180
)
$ErrorActionPreference = "Stop"
$BackendUrl = $BackendUrl.TrimEnd("/")
$RuntimeUrl = $RuntimeUrl.TrimEnd("/")
if (-not (Test-Path -LiteralPath $DatasetFile -PathType Leaf)) { throw "Dataset file not found: $DatasetFile" }
$dataset = Get-Content -LiteralPath $DatasetFile -Raw -Encoding utf8 | ConvertFrom-Json
if (-not $dataset.version -or @($dataset.cases).Count -eq 0) { throw "Dataset must contain a version and at least one case." }
foreach ($case in $dataset.cases) {
    if (-not $case.id -or -not $case.question) { throw "Each case requires id and question." }
    if (-not ($case.question -match "[\u1100-\u11FF\u3130-\u318F\uAC00-\uD7AF]")) { throw "Case '$($case.id)' does not contain Korean text." }
}
$health = Invoke-RestMethod -Method Get -Uri "$BackendUrl/health" -TimeoutSec 15
if (-not $health) { throw "Backend health check returned an empty response." }
$models = Invoke-RestMethod -Method Get -Uri "$RuntimeUrl/v1/models" -TimeoutSec 30
$model = @($models.data | Where-Object { $_.id } | Select-Object -First 1)[0]
if (-not $model) { throw "Runtime /v1/models did not report a loaded model." }
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$results = [System.Collections.Generic.List[object]]::new()
foreach ($case in $dataset.cases) {
    Write-Host "[$($case.id)] Sending Korean query through CRAI Backend and Runtime..."
    $body = @{
        model = [string]$model.id
        messages = @(@{ role = "user"; content = [string]$case.question })
        stream = $false
        max_tokens = $MaxTokens
    } | ConvertTo-Json -Depth 20
    $started = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $response = Invoke-RestMethod -Method Post -Uri "$BackendUrl/api/chat" -ContentType "application/json; charset=utf-8" -Body ([System.Text.Encoding]::UTF8.GetBytes($body)) -TimeoutSec $TimeoutSec
        $started.Stop()
        $answer = [string]$response.choices[0].message.content
        if ([string]::IsNullOrWhiteSpace($answer)) { throw "Backend returned no assistant content." }
        $evidenceFlow = $response.crai_evidence_flow
        $result = [ordered]@{
            id = $case.id
            question = $case.question
            success = $true
            elapsed_ms = $started.ElapsedMilliseconds
            model = $model.id
            query_execution_id = $response.crai_query_execution_id
            evidence_flow = $evidenceFlow
            answer = $answer
            answer_has_korean = [bool]($answer -match "[\u1100-\u11FF\u3130-\u318F\uAC00-\uD7AF]")
            expected_terms = @($case.expected_terms)
            expected_terms_found = @($case.expected_terms | Where-Object { $answer.Contains([string]$_) })
        }
        if ($case.expected_terms -and $result.expected_terms_found.Count -eq 0) { $result.quality_warning = "No expected term appeared in the final answer; inspect evidence and answer manually." }
    } catch {
        $started.Stop()
        $result = [ordered]@{ id = $case.id; question = $case.question; success = $false; elapsed_ms = $started.ElapsedMilliseconds; error = $_.Exception.Message }
    }
    $results.Add([pscustomobject]$result)
    $casePath = Join-Path $OutputDirectory "$stamp-$($case.id).json"
    $result | ConvertTo-Json -Depth 50 | Set-Content -LiteralPath $casePath -Encoding utf8
    if (-not $result.success) { Write-Warning "Case '$($case.id)' failed: $($result.error)" }
}
$summary = [ordered]@{
    created_at = (Get-Date).ToUniversalTime().ToString("o")
    dataset_file = (Resolve-Path -LiteralPath $DatasetFile).Path
    dataset_version = $dataset.version
    backend_url = $BackendUrl
    runtime_url = $RuntimeUrl
    model = $model.id
    total_cases = $results.Count
    successful_cases = @($results | Where-Object success).Count
    failed_cases = @($results | Where-Object { -not $_.success }).Count
    korean_answer_cases = @($results | Where-Object { $_.success -and $_.answer_has_korean }).Count
    results = @($results)
}
$summaryPath = Join-Path $OutputDirectory "$stamp-summary.json"
$summary | ConvertTo-Json -Depth 60 | Set-Content -LiteralPath $summaryPath -Encoding utf8
Write-Host "Korean Runtime evaluation: $($summary.successful_cases)/$($summary.total_cases) successful; summary: $summaryPath"
if ($summary.failed_cases -gt 0) { exit 1 }
