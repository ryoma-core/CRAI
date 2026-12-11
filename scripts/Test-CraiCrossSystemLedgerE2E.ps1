[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ProjectId,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [switch]$ConfirmDisposableProject,
    [ValidateRange(5,120)][int]$RequestTimeoutSeconds = 30,
    [string]$OutputPath = '.\artifacts\cross-system-ledger-e2e.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
if (-not $ConfirmDisposableProject) {
    throw 'This test appends two immutable ledger events and cannot delete them. Supply -ConfirmDisposableProject only for a disposable CRAI Project.'
}
if ([string]::IsNullOrWhiteSpace($ControlToken) -or $ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw 'ControlToken or CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
if ($ProjectId.Length -gt 128 -or $ProjectId -match '[\x00-\x1f]') {
    throw 'ProjectId is invalid.'
}

$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1')
)) {
    throw 'Ledger E2E requires HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}

Add-Type -AssemblyName System.Net.Http
$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds($RequestTimeoutSeconds)
$runId = [Guid]::NewGuid().ToString('N')
$started = [DateTime]::UtcNow
$steps = [Collections.Generic.List[object]]::new()
$failure = $null
$parentEventId = $null
$childEventId = $null
$parentExternalId = "crai-acceptance-$runId-parent"
$childExternalId = "crai-acceptance-$runId-child"

function Invoke-CraiLedgerApi {
    param(
        [Parameter(Mandatory=$true)][string]$Method,
        [Parameter(Mandatory=$true)][string]$Path,
        [object]$Body
    )
    $request = [System.Net.Http.HttpRequestMessage]::new(
        [System.Net.Http.HttpMethod]::new($Method),
        ($base + $Path)
    )
    [void]$request.Headers.Accept.ParseAdd('application/json')
    [void]$request.Headers.TryAddWithoutValidation('x-crai-control-token', $ControlToken)
    if ($null -ne $Body) {
        $json = ConvertTo-Json -InputObject $Body -Depth 16 -Compress
        $request.Content = [System.Net.Http.StringContent]::new($json, [Text.Encoding]::UTF8, 'application/json')
    }
    try {
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $raw = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $parsed = $null
            if (-not [string]::IsNullOrWhiteSpace($raw)) {
                try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
            }
            return [pscustomobject]@{ status=[int]$response.StatusCode; body=$parsed; raw=$raw }
        } finally {
            $response.Dispose()
        }
    } finally {
        $request.Dispose()
    }
}

function Add-Step {
    param([string]$Name,[bool]$Passed,[string]$Detail)
    $steps.Add([pscustomobject]@{
        name = $Name
        status = if ($Passed) { 'PASS' } else { 'FAIL' }
        detail = $Detail
    })
    if (-not $Passed) { throw "$Name failed: $Detail" }
}

try {
    $projectSegment = [Uri]::EscapeDataString($ProjectId)
    $before = Invoke-CraiLedgerApi -Method 'GET' -Path "/api/projects/$projectSegment/events/verify"
    Add-Step 'baseline_ledger_integrity' ($before.status -eq 200 -and $before.body.verified -eq $true) "HTTP $($before.status); status=$($before.body.status)"

    $parentRequest = @{
        source = 'ui'
        event_type = 'ui.acceptance.ledger_parent'
        external_event_id = $parentExternalId
        correlation_id = $runId
        actor = 'crai-acceptance'
        payload = @{ acceptance_run_id=$runId; purpose='cross-system-ledger-e2e-parent' }
    }
    $parent = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events" -Body $parentRequest
    if ($parent.status -ne 200 -or -not $parent.body.id -or -not $parent.body.payload_sha256) {
        Add-Step 'parent_event_ingest' $false "HTTP $($parent.status); $($parent.raw)"
    }
    $parentEventId = [string]$parent.body.id
    Add-Step 'parent_event_ingest' ($parent.body.append_only -eq $true -and $parent.body.idempotent_replay -eq $false) 'Append-only parent event was persisted with a payload fingerprint.'

    $childRequest = @{
        source = 'ui'
        event_type = 'ui.acceptance.ledger_child'
        external_event_id = $childExternalId
        correlation_id = $runId
        actor = 'crai-acceptance'
        payload = @{ acceptance_run_id=$runId; purpose='cross-system-ledger-e2e-child'; causation_id=$parentEventId }
    }
    $child = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events" -Body $childRequest
    if ($child.status -ne 200 -or -not $child.body.id -or -not $child.body.payload_sha256) {
        Add-Step 'causal_child_event_ingest' $false "HTTP $($child.status); $($child.raw)"
    }
    $childEventId = [string]$child.body.id
    Add-Step 'causal_child_event_ingest' ($child.body.causation_id -eq $parentEventId -and $child.body.append_only -eq $true) 'Child event references the earlier parent event.'

    $replay = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events" -Body $childRequest
    Add-Step 'idempotent_replay' ($replay.status -eq 200 -and $replay.body.idempotent_replay -eq $true -and $replay.body.id -eq $childEventId -and $replay.body.payload_sha256 -eq $child.body.payload_sha256) "HTTP $($replay.status); replay=$($replay.body.idempotent_replay); same_event_id=$($replay.body.id -eq $childEventId)"

    $conflictingRequest = @{
        source = 'ui'
        event_type = 'ui.acceptance.ledger_child'
        external_event_id = $childExternalId
        correlation_id = $runId
        actor = 'crai-acceptance'
        payload = @{ acceptance_run_id=$runId; purpose='conflicting-payload-must-not-overwrite'; causation_id=$parentEventId }
    }
    $conflict = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events" -Body $conflictingRequest
    Add-Step 'conflicting_replay_rejected' ($conflict.status -eq 409 -and $conflict.body.idempotent_replay -eq $false) "Conflicting reuse returned HTTP $($conflict.status)."

    $expected = @{
        source = 'ui'
        expected_events = @(
            @{ external_event_id=$parentExternalId; event_type='ui.acceptance.ledger_parent'; payload_sha256=$parent.body.payload_sha256 },
            @{ external_event_id=$childExternalId; event_type='ui.acceptance.ledger_child'; payload_sha256=$child.body.payload_sha256 }
        )
    }
    $reconciliation = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events/reconcile" -Body $expected
    Add-Step 'strong_producer_reconciliation' ($reconciliation.status -eq 200 -and $reconciliation.body.complete -eq $true -and $reconciliation.body.present_count -eq 2 -and $reconciliation.body.mismatched_count -eq 0 -and $reconciliation.body.missing_count -eq 0) "HTTP $($reconciliation.status); complete=$($reconciliation.body.complete); present=$($reconciliation.body.present_count)/2"

    $wrongDigest = if ([string]$child.body.payload_sha256 -match '^0') { 'f' * 64 } else { '0' * 64 }
    $mismatchRequest = @{
        source = 'ui'
        expected_events = @(
            @{ external_event_id=$childExternalId; event_type='ui.acceptance.wrong_type'; payload_sha256=$wrongDigest }
        )
    }
    $mismatch = Invoke-CraiLedgerApi -Method 'POST' -Path "/api/projects/$projectSegment/events/reconcile" -Body $mismatchRequest
    $mismatchRow = @($mismatch.body.mismatched_events | Where-Object external_event_id -eq $childExternalId | Select-Object -First 1)
    Add-Step 'reconciliation_mismatch_detection' ($mismatch.status -eq 200 -and $mismatch.body.complete -eq $false -and $mismatch.body.mismatched_count -eq 1 -and $mismatchRow.Count -eq 1 -and $mismatchRow[0].event_type_mismatch -eq $true -and $mismatchRow[0].payload_mismatch -eq $true) "HTTP $($mismatch.status); mismatches=$($mismatch.body.mismatched_count)."

    $causal = Invoke-CraiLedgerApi -Method 'GET' -Path "/api/projects/$projectSegment/events/$([Uri]::EscapeDataString($childEventId))/trace"
    $causalIds = @($causal.body.events | ForEach-Object { [string]$_.id })
    Add-Step 'causal_trace' ($causal.status -eq 200 -and $causalIds -contains $parentEventId -and $causalIds -contains $childEventId -and $causal.body.target_event_id -eq $childEventId) "HTTP $($causal.status); events=$($causal.body.event_count); parent_and_child_present=$(($causalIds -contains $parentEventId) -and ($causalIds -contains $childEventId))."

    $after = Invoke-CraiLedgerApi -Method 'GET' -Path "/api/projects/$projectSegment/events/verify"
    $baselineCount = [int64]$before.body.checked_events
    $finalCount = [int64]$after.body.checked_events
    Add-Step 'append_only_integrity_and_replay_cardinality' ($after.status -eq 200 -and $after.body.verified -eq $true -and $finalCount -ge ($baselineCount + 2)) "verified=$($after.body.verified); ledger_count_before=$baselineCount; ledger_count_after=$finalCount; expected_new_events=2."

} catch {
    $failure = $_.Exception.Message
} finally {
    $client.Dispose()
}

$status = if ($failure) { 'FAIL' } elseif (@($steps | Where-Object status -eq 'FAIL').Count -gt 0) { 'FAIL' } else { 'PASS' }
$report = [ordered]@{
    schema_version = 1
    test = 'crai_cross_system_ledger_producer_reconciliation'
    run_id = $runId
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    project_id = $ProjectId
    source = 'ui'
    parent_external_event_id = $parentExternalId
    parent_event_id = $parentEventId
    child_external_event_id = $childExternalId
    child_event_id = $childEventId
    status = $status
    steps = @($steps)
    failure = $failure
    append_only_test_events_remain = [bool]($parentEventId -or $childEventId)
    security_notes = @(
        'Control tokens and raw authorization headers are never written to the report.',
        'The test appends exactly two immutable source events to the selected disposable project. Idempotent replay and read-only reconciliation must not append additional events.',
        'A conflicting replay is expected to return HTTP 409 and must not overwrite the original payload.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
$directory = Split-Path -Parent $destination
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Cross-System Ledger E2E: $status"
Write-Host "Report: $destination"
if ($failure) { Write-Error $failure }
if ($status -ne 'PASS') { exit 2 }
