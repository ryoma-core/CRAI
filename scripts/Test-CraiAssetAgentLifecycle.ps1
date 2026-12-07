[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$AssetProjectId,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [switch]$ConfirmDisposableTestAgent,
    [ValidateRange(5,60)][int]$RequestTimeoutSeconds = 20,
    [string]$OutputPath = '.\artifacts\asset-agent-lifecycle.json'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http
if (-not $ConfirmDisposableTestAgent) {
    throw 'This test creates and revokes a temporary paired Agent. Supply -ConfirmDisposableTestAgent only for an Asset Project where a disposable test Agent is acceptable.'
}
if ([string]::IsNullOrWhiteSpace($ControlToken) -or $ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw 'ControlToken or CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
if ($AssetProjectId.Length -gt 128 -or $AssetProjectId -match '[\x00-\x1f]') {
    throw 'AssetProjectId is invalid.'
}
$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1')
)) {
    throw 'Asset Agent lifecycle tests require HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}
$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
$started = [DateTime]::UtcNow
$runId = [Guid]::NewGuid().ToString('N')
$steps = [Collections.Generic.List[object]]::new()
$agentId = $null
$agentToken = $null
$revoked = $false
$failure = $null
$handler = [System.Net.Http.HttpClientHandler]::new()
$client = [System.Net.Http.HttpClient]::new($handler)
$client.Timeout = [TimeSpan]::FromSeconds($RequestTimeoutSeconds)

function Invoke-CraiAssetApi {
    param(
        [Parameter(Mandatory=$true)][string]$Method,
        [Parameter(Mandatory=$true)][string]$Path,
        [hashtable]$Headers = @{},
        [object]$Body
    )
    $request = [System.Net.Http.HttpRequestMessage]::new(
        [System.Net.Http.HttpMethod]::new($Method),
        ($base + $Path)
    )
    [void]$request.Headers.Accept.ParseAdd('application/json')
    foreach ($key in $Headers.Keys) {
        [void]$request.Headers.TryAddWithoutValidation([string]$key, [string]$Headers[$key])
    }
    if ($null -ne $Body) {
        $json = ConvertTo-Json -InputObject $Body -Depth 12 -Compress
        $request.Content = [System.Net.Http.StringContent]::new($json, [Text.Encoding]::UTF8, 'application/json')
    }
    try {
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $text = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $parsed = $null
            if (-not [string]::IsNullOrWhiteSpace($text)) {
                try { $parsed = $text | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null }
            }
            return [pscustomobject]@{
                status = [int]$response.StatusCode
                body = $parsed
                raw = $text
            }
        } finally {
            $response.Dispose()
        }
    } finally {
        $request.Dispose()
    }
}
function Add-Step([string]$Name,[bool]$Passed,[string]$Detail) {
    $steps.Add([pscustomobject]@{
        name = $Name
        status = if ($Passed) { 'PASS' } else { 'FAIL' }
        detail = $Detail
    })
    if (-not $Passed) { throw "$Name failed: $Detail" }
}

try {
    $controlHeaders = @{ 'x-crai-control-token' = $ControlToken }
    $projectSegment = [Uri]::EscapeDataString($AssetProjectId)
    $pairing = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-projects/$projectSegment/pairing-code" -Headers $controlHeaders
    if ($pairing.status -ne 200 -or -not $pairing.body.pairing_code) {
        Add-Step 'pairing_code_issue' $false "HTTP $($pairing.status); $($pairing.raw)"
    }
    $code = [string]$pairing.body.pairing_code
    if ($code -notmatch '^[A-Fa-f0-9]{16}$' -or [int]$pairing.body.expires_in_seconds -le 0) {
        Add-Step 'pairing_code_shape_and_ttl' $false 'Backend returned an invalid pairing code or expiry.'
    }
    Add-Step 'pairing_code_issue' $true "One-time code issued with TTL $($pairing.body.expires_in_seconds)s; secret omitted from report."

    $agentName = 'CRAI Acceptance ' + $runId.Substring(0,12)
    $enrollment = Invoke-CraiAssetApi -Method 'POST' -Path '/api/asset-agent/enroll' -Body @{
        pairing_code = $code
        name = $agentName
        os = 'windows'
        blender_path = $null
        blender_version = $null
    }
    if ($enrollment.status -ne 200 -or -not $enrollment.body.device_id -or -not $enrollment.body.token) {
        Add-Step 'agent_enrollment' $false "HTTP $($enrollment.status); $($enrollment.raw)"
    }
    $agentId = [string]$enrollment.body.device_id
    $agentToken = [string]$enrollment.body.token
    if ($agentToken.Length -lt 32 -or $agentToken.Length -gt 256) {
        Add-Step 'agent_enrollment' $false 'Backend returned an invalid Agent credential length.'
    }
    Add-Step 'agent_enrollment' $true 'Disposable Agent enrolled; credential omitted from report.'

    $agentHeaders = @{ 'x-crai-agent-token' = $agentToken }
    $heartbeat1 = Invoke-CraiAssetApi -Method 'POST' -Path '/api/asset-agent/heartbeat' -Headers $agentHeaders
    if ($heartbeat1.status -ne 200 -or $heartbeat1.body.status -ne 'online' -or $heartbeat1.body.device_id -ne $agentId) {
        Add-Step 'agent_heartbeat' $false "Initial heartbeat returned HTTP $($heartbeat1.status)."
    }
    Start-Sleep -Milliseconds 250
    $heartbeat2 = Invoke-CraiAssetApi -Method 'POST' -Path '/api/asset-agent/heartbeat' -Headers $agentHeaders
    if ($heartbeat2.status -ne 200 -or $heartbeat2.body.status -ne 'online') {
        Add-Step 'agent_reconnect_heartbeat' $false "Repeated heartbeat returned HTTP $($heartbeat2.status)."
    }
    Add-Step 'agent_heartbeat_and_reconnect' $true 'Two authenticated heartbeats succeeded using the enrolled credential.'

    $replay = Invoke-CraiAssetApi -Method 'POST' -Path '/api/asset-agent/enroll' -Body @{
        pairing_code = $code
        name = ($agentName + ' replay')
        os = 'windows'
        blender_path = $null
        blender_version = $null
    }
    Add-Step 'pairing_code_replay_denied' ($replay.status -eq 401) "Reusing a consumed code returned HTTP $($replay.status)."

    $revocation = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-agents/$([Uri]::EscapeDataString($agentId))/revoke" -Headers $controlHeaders
    if ($revocation.status -ne 200 -or $revocation.body.status -ne 'revoked') {
        Add-Step 'agent_revocation' $false "Revocation returned HTTP $($revocation.status); $($revocation.raw)"
    }
    $revoked = $true
    Add-Step 'agent_revocation' $true 'Disposable Agent was revoked.'

    $afterRevoke = Invoke-CraiAssetApi -Method 'POST' -Path '/api/asset-agent/heartbeat' -Headers $agentHeaders
    Add-Step 'revoked_credential_denied' ($afterRevoke.status -eq 401 -or $afterRevoke.status -eq 403) "Heartbeat with revoked credential returned HTTP $($afterRevoke.status)."
} catch {
    $failure = $_.Exception.Message
} finally {
    if ($agentId -and -not $revoked) {
        try {
            $cleanup = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-agents/$([Uri]::EscapeDataString($agentId))/revoke" -Headers @{ 'x-crai-control-token' = $ControlToken }
            if ($cleanup.status -eq 200) {
                $revoked = $true
                $steps.Add([pscustomobject]@{ name='cleanup_revoke'; status='PASS'; detail='Temporary Agent revoked during failure cleanup.' })
            } else {
                $cleanupFailure = "Cleanup revocation failed with HTTP $($cleanup.status)."
                $failure = if ($failure) { "$failure | $cleanupFailure" } else { $cleanupFailure }
            }
        } catch {
            $cleanupFailure = "Cleanup revocation failed: $($_.Exception.Message)"
            $failure = if ($failure) { "$failure | $cleanupFailure" } else { $cleanupFailure }
        }
    }
    $client.Dispose()
    $handler.Dispose()
}

$status = if ($failure) { 'FAIL' } elseif (@($steps | Where-Object status -eq 'FAIL').Count -gt 0) { 'FAIL' } else { 'PASS' }
$report = [ordered]@{
    schema_version = 1
    test = 'crai_asset_agent_pairing_heartbeat_revocation'
    run_id = $runId
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    asset_project_id = $AssetProjectId
    temporary_agent_id = $agentId
    temporary_agent_revoked = $revoked
    status = $status
    steps = @($steps)
    failure = $failure
    security_notes = @(
        'The control token, pairing code and Agent credential are never written to the report.',
        'This API lifecycle probe verifies pairing, one-time code replay denial, authenticated heartbeat and revocation. It does not launch the local Windows Agent process or certify desktop-session reconnect.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
$directory = Split-Path -Parent $destination
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Asset Agent lifecycle: $status"
Write-Host "Temporary Agent revoked: $revoked"
Write-Host "Report: $destination"
if ($status -ne 'PASS') {
    if ($failure) { Write-Error $failure }
    exit 2
}
