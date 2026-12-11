[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ProjectId,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [string]$HumanLabelsFile,
    [switch]$SubmitHumanLabels,
    [switch]$ConfirmHumanLabels,
    [ValidateRange(1,5000)][int]$MinimumLabelCount = 10,
    [string]$OutputPath = '.\artifacts\agent-arbitration-evaluation.json'
)

$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($ControlToken) -or $ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw 'ControlToken or CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
if ($ProjectId.Length -gt 128 -or $ProjectId -match '[\x00-\x1f]') { throw 'ProjectId is invalid.' }
if ($SubmitHumanLabels -and -not $ConfirmHumanLabels) {
    throw 'Submitting human arbitration labels appends permanent adjudication records. Supply -ConfirmHumanLabels explicitly.'
}
if ($SubmitHumanLabels -and -not $HumanLabelsFile) {
    throw '-SubmitHumanLabels requires -HumanLabelsFile.'
}
if ($HumanLabelsFile) {
    $HumanLabelsFile = [IO.Path]::GetFullPath($HumanLabelsFile)
    if (-not (Test-Path -LiteralPath $HumanLabelsFile -PathType Leaf)) {
        throw "Human labels file not found: $HumanLabelsFile"
    }
}

$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1')
)) {
    throw 'Agent arbitration evaluation requires HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}
$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
$outputFullPath = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
if ($HumanLabelsFile -and $outputFullPath.Equals($HumanLabelsFile,[System.StringComparison]::OrdinalIgnoreCase)) {
    throw 'OutputPath must not overwrite the human-authored labels file.'
}

$labels = [System.Collections.Generic.List[object]]::new()
if ($HumanLabelsFile) {
    $lineNumber = 0
    foreach ($line in Get-Content -LiteralPath $HumanLabelsFile) {
        $lineNumber++
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        try { $label = $line | ConvertFrom-Json -ErrorAction Stop } catch {
            throw "Invalid human label JSONL at line $($lineNumber): $($_.Exception.Message)"
        }
        $runId = [string]$label.run_id
        $findingId = [string]$label.finding_id
        $labelerId = [string]$label.labeler_id
        $rationale = [string]$label.rationale
        $expectedDecision = [string]$label.expected_decision
        if ([string]::IsNullOrWhiteSpace($runId) -or
            [string]::IsNullOrWhiteSpace($findingId) -or
            [string]::IsNullOrWhiteSpace($labelerId) -or
            [string]::IsNullOrWhiteSpace($rationale) -or
            $rationale.Length -gt 4096 -or
            $runId.Length -gt 128 -or
            $findingId.Length -gt 128 -or
            $labelerId.Length -gt 128 -or
            @('accept','reject','defer') -notcontains $expectedDecision) {
            throw "Human label line $($lineNumber) contains invalid or unbounded fields."
        }
        $evidenceRefs = @($label.evidence_refs | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } | ForEach-Object { [string]$_ })
        $oversizedEvidenceRefs = @($evidenceRefs | Where-Object { $_.Length -gt 256 })
        if ($evidenceRefs.Count -gt 32 -or $oversizedEvidenceRefs.Count -gt 0) {
            throw "Human label line $($lineNumber) has too many or oversized evidence_refs."
        }
        $labels.Add([pscustomobject]@{
            run_id = [string]$label.run_id
            finding_id = [string]$label.finding_id
            expected_decision = [string]$label.expected_decision
            labeler_id = [string]$label.labeler_id
            rationale = [string]$label.rationale
            evidence_refs = $evidenceRefs
        })
    }
    if ($labels.Count -lt 1) { throw 'Human labels file contains no non-empty JSONL records.' }
}

Add-Type -AssemblyName System.Net.Http
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(60)
[void]$client.DefaultRequestHeaders.Accept.ParseAdd('application/json')
[void]$client.DefaultRequestHeaders.TryAddWithoutValidation('x-crai-control-token',$ControlToken)
$started = [DateTime]::UtcNow
$submitted = [System.Collections.Generic.List[object]]::new()
$failure = $null

function Invoke-ArbitrationApi {
    param([string]$Method,[string]$Path,[object]$Body)
    $request = [System.Net.Http.HttpRequestMessage]::new([System.Net.Http.HttpMethod]::new($Method),($base + $Path))
    if ($null -ne $Body) {
        $json = ConvertTo-Json -InputObject $Body -Depth 12 -Compress
        $request.Content = [System.Net.Http.StringContent]::new($json,[Text.Encoding]::UTF8,'application/json')
    }
    try {
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $raw = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $parsed = $null
            if ($raw) { try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null } }
            if (-not $response.IsSuccessStatusCode) {
                $message = if ($parsed.error) { [string]$parsed.error } else { $raw }
                throw "Agent arbitration API HTTP $([int]$response.StatusCode): $message"
            }
            return $parsed
        } finally { $response.Dispose() }
    } finally { $request.Dispose() }
}

try {
    if ($SubmitHumanLabels) {
        foreach ($label in $labels) {
            $body = @{
                project_id = $ProjectId
                run_id = $label.run_id
                finding_id = $label.finding_id
                expected_decision = $label.expected_decision
                labeler_id = $label.labeler_id
                rationale = $label.rationale
                evidence_refs = @($label.evidence_refs)
            }
            $response = Invoke-ArbitrationApi -Method 'POST' -Path '/api/evaluation/agent-arbitration/labels' -Body $body
            if (-not $response.saved -or -not $response.id) {
                throw "Human label submission did not return a persisted label ID for finding $($label.finding_id)."
            }
            $submitted.Add([pscustomobject]@{
                id = [string]$response.id
                run_id = [string]$response.run_id
                finding_id = [string]$response.finding_id
                expected_decision = [string]$response.expected_decision
                actual_decision = [string]$response.actual_decision
                agreement = [bool]$response.agreement
                labeler_identity_assurance = [string]$response.labeler_identity_assurance
            })
        }
    }

    $benchmark = Invoke-ArbitrationApi -Method 'GET' -Path '/api/evaluation/agent-arbitration' -Body $null
    $history = Invoke-ArbitrationApi -Method 'GET' -Path '/api/evaluation/agent-arbitration/history' -Body $null
    $qualityPath = '/api/evaluation/agent-arbitration/quality?project_id=' + [Uri]::EscapeDataString($ProjectId)
    $quality = Invoke-ArbitrationApi -Method 'GET' -Path $qualityPath -Body $null
    $labelCount = [int]$quality.label_count
    $status = if ($quality.labels_truncated -eq $true -or $quality.disagreements_truncated -eq $true) { 'INCONCLUSIVE' } elseif ($labelCount -lt $MinimumLabelCount) { 'INSUFFICIENT_LABELS' } else { 'PASS' }
} catch {
    $failure = $_.Exception.Message
    $status = 'FAIL'
} finally {
    $client.Dispose()
}

$report = [ordered]@{
    schema_version = 1
    evaluation = 'crai_agent_arbitration_human_adjudication'
    status = $status
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    project_id = $ProjectId
    benchmark = $benchmark
    persisted_history = $history
    human_label_quality = $quality
    submitted_labels = @($submitted)
    submitted_label_count = $submitted.Count
    required_minimum_label_count = $MinimumLabelCount
    failure = $failure
    interpretation = @(
        'Agreement is measured against persisted human labels and is not a calibrated model-quality score.',
        'The benchmark and persisted Developer history are Backend-wide summaries; the human label quality and disagreement examples are scoped to the selected Project.',
        'Labeler identity is caller-asserted by the API; the system does not independently authenticate the human reviewer identity.',
        'Disagreement examples are bounded to the newest 100 and may be truncated when more disagreements exist.',
        'Submitting labels is append-only. Repeated labels from the same labeler/finding are retained; quality uses the latest label per run, finding, and labeler.'
    )
}
$directory = Split-Path -Parent $outputFullPath
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 24 | Set-Content -LiteralPath $outputFullPath -Encoding UTF8
Write-Host "Agent Arbitration Evaluation: $status"
Write-Host "Human labels=$($quality.label_count); agreement=$($quality.agreement_rate); disagreements=$($quality.disagreement_count)"
Write-Host "Report: $outputFullPath"
if ($failure) { Write-Error $failure }
if ($status -ne 'PASS') { exit 2 }
