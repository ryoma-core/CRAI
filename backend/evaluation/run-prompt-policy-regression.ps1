[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$BaselineBaseUrl,
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$CandidateBaseUrl,
    [string]$DatasetPath = (Join-Path $PSScriptRoot "prompt-policy-regression-v1.json"),
    [string]$OutputPath = (Join-Path $PWD "prompt-policy-regression-report.json"),
    [string]$Model = "",
    [ValidateRange(1, 8192)]
    [int]$MaxTokens = 2048
)

$ErrorActionPreference = "Stop"

function Invoke-CraiPromptCase {
    param([string]$BaseUrl, [string]$Question, [string]$ModelName, [int]$TokenLimit)

    $payload = @{
        messages = @(@{ role = "user"; content = $Question })
        stream = $false
        temperature = 0
        seed = 42
        max_tokens = $TokenLimit
    }
    if (-not [string]::IsNullOrWhiteSpace($ModelName)) { $payload.model = $ModelName }

    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    $response = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/chat" -ContentType "application/json" -Body ($payload | ConvertTo-Json -Depth 12)
    $watch.Stop()

    $answer = $response.choices[0].message.content
    if ([string]::IsNullOrWhiteSpace([string]$answer)) {
        throw "Backend '$BaseUrl' returned an empty answer."
    }

    [pscustomobject]@{
        answer = [string]$answer
        model = [string]$response.model
        elapsed_ms = $watch.ElapsedMilliseconds
        context_budget = $response.crai_context_budget
    }
}

if (-not (Test-Path -LiteralPath $DatasetPath -PathType Leaf)) {
    throw "Prompt policy dataset not found: $DatasetPath"
}
if ($BaselineBaseUrl.TrimEnd('/') -eq $CandidateBaseUrl.TrimEnd('/')) {
    throw "Baseline and candidate must be separate Backend instances. A same-instance run is not a before/after comparison."
}

$datasetBytes = [System.IO.File]::ReadAllBytes((Resolve-Path -LiteralPath $DatasetPath))
$sha256 = [System.Security.Cryptography.SHA256]::Create()
try {
    $datasetHash = ([BitConverter]::ToString($sha256.ComputeHash($datasetBytes))).Replace("-", "").ToLowerInvariant()
} finally {
    $sha256.Dispose()
}
$dataset = [System.Text.Encoding]::UTF8.GetString($datasetBytes) | ConvertFrom-Json
if (-not $dataset.version -or -not $dataset.cases -or $dataset.cases.Count -eq 0) {
    throw "Dataset must contain a version and at least one case."
}

$results = [System.Collections.Generic.List[object]]::new()
foreach ($case in $dataset.cases) {
    Write-Host "[$($case.id)] baseline..."
    $baseline = Invoke-CraiPromptCase -BaseUrl $BaselineBaseUrl -Question $case.question -ModelName $Model -TokenLimit $MaxTokens
    Write-Host "[$($case.id)] candidate..."
    $candidate = Invoke-CraiPromptCase -BaseUrl $CandidateBaseUrl -Question $case.question -ModelName $Model -TokenLimit $MaxTokens

    if ($baseline.model -and $candidate.model -and $baseline.model -ne $candidate.model) {
        throw "Model mismatch for case $($case.id): baseline='$($baseline.model)', candidate='$($candidate.model)'."
    }

    $candidatePolicy = $candidate.context_budget.prompt_policy
    $results.Add([pscustomobject]@{
        case_id = $case.id
        expected_intent = $case.expected_intent
        policy_intent = $candidatePolicy.intent
        policy_intent_matches_expected = ($candidatePolicy.intent -eq $case.expected_intent)
        candidate_policy_ids = $candidatePolicy.policy_ids
        baseline = $baseline
        candidate = $candidate
        answer_changed = ($baseline.answer -cne $candidate.answer)
        candidate_policy = $candidatePolicy
        prompt_token_comparison = $candidate.context_budget.prompt_policy_comparison
    })
}

$changed = @($results | Where-Object { $_.answer_changed }).Count
$intentMismatches = @($results | Where-Object { -not $_.policy_intent_matches_expected }).Count
$tokenSavings = @($results | ForEach-Object { $_.prompt_token_comparison.token_savings } | Where-Object { $_ -is [System.ValueType] })
$meanSavings = if ($tokenSavings.Count -gt 0) { [Math]::Round(($tokenSavings | Measure-Object -Average).Average, 2) } else { $null }

$report = [pscustomobject]@{
    report_version = "1.0.0"
    dataset_version = $dataset.version
    dataset_sha256 = $datasetHash
    created_at_utc = [DateTime]::UtcNow.ToString("o")
    baseline_backend = $BaselineBaseUrl.TrimEnd('/')
    candidate_backend = $CandidateBaseUrl.TrimEnd('/')
    requested_model = $Model
    max_tokens = $MaxTokens
    case_count = $results.Count
    answer_changed_count = $changed
    policy_intent_mismatch_count = $intentMismatches
    mean_candidate_token_savings = $meanSavings
    semantic_quality = "not_automatically_judged"
    review_required = $true
    cases = @($results)
}

$directory = Split-Path -Parent $OutputPath
if ($directory -and -not (Test-Path -LiteralPath $directory)) {
    New-Item -ItemType Directory -Path $directory -Force | Out-Null
}
$report | ConvertTo-Json -Depth 30 | Set-Content -LiteralPath $OutputPath -Encoding utf8
Write-Host "Prompt policy regression report: $OutputPath"
Write-Host "Cases: $($report.case_count); changed answers: $($report.answer_changed_count); intent mismatches: $($report.policy_intent_mismatch_count); mean token savings: $($report.mean_candidate_token_savings)"
Write-Warning "Answer changes are not automatically classified as quality improvements or regressions. Review paired outputs and evidence."
