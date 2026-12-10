[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$AssetProjectId,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [switch]$ConfirmAssetPipelineExecution,
    [ValidateRange(60,3600)][int]$TimeoutSeconds = 1800,
    [ValidateRange(2,30)][int]$PollIntervalSeconds = 5,
    [string]$BlenderJobType = 'static_prop',
    [string]$OutputPath = '.\artifacts\asset-pipeline-e2e.json'
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http
if (-not $ConfirmAssetPipelineExecution) {
    throw 'This test creates and approves a real Blender-to-Bevy Asset Job in the selected Asset Project. Supply -ConfirmAssetPipelineExecution only for a disposable test Asset Project.'
}
if ([string]::IsNullOrWhiteSpace($ControlToken) -or $ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw 'ControlToken or CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
if ($BlenderJobType -notin @('static_prop','humanoid_character','modular_environment','animation_authoring','rig_retargeting','facial_animation','texture_atlas','material_builder','lod_generation')) {
    throw 'BlenderJobType is not supported by asset_pipeline_e2e.'
}
$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1' -or $backendUri.Host -eq '[::1]')
)) {
    throw 'Asset Pipeline E2E requires HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}

$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
$runId = [Guid]::NewGuid().ToString('N')
$started = [DateTime]::UtcNow
$jobId = $null
$jobApproved = $false
$terminal = $false
$failure = $null
$lastJob = $null
$handler = [System.Net.Http.HttpClientHandler]::new()
$client = [System.Net.Http.HttpClient]::new($handler)
$client.Timeout = [TimeSpan]::FromSeconds(30)
$headers = @{ 'x-crai-control-token' = $ControlToken }

function Invoke-CraiAssetApi {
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
    foreach ($key in $headers.Keys) {
        [void]$request.Headers.TryAddWithoutValidation([string]$key, [string]$headers[$key])
    }
    if ($null -ne $Body) {
        $json = ConvertTo-Json -InputObject $Body -Depth 16 -Compress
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
            return [pscustomobject]@{ status=[int]$response.StatusCode; body=$parsed; raw=$text }
        } finally {
            $response.Dispose()
        }
    } finally {
        $request.Dispose()
    }
}

try {
    $projectList = Invoke-CraiAssetApi -Method 'GET' -Path '/api/asset-projects'
    if ($projectList.status -ne 200) { throw "Unable to read Asset Projects (HTTP $($projectList.status))." }
    $projectRows = @($projectList.body.items) | Where-Object { $_.id -eq $AssetProjectId }
    if ($projectRows.Count -eq 0) { throw "Asset Project '$AssetProjectId' was not found." }
    $project = $projectRows | Where-Object { $_.target_project_id } | Select-Object -First 1
    if (-not $project) { throw 'Asset Project must be linked to its Bevy Game Project before running the full pipeline.' }
    if ([string]::IsNullOrWhiteSpace([string]$project.game_project_directory_label)) { throw 'The Asset Agent must register the linked Bevy Game Project directory before running the full pipeline.' }
    # list_projects returns one row per paired Agent. Select a live Agent explicitly;
    # a revoked disposable Agent from the pairing lifecycle probe must never mask it.
    $onlineAgentRow = $projectRows |
        Where-Object { $_.agent -and $_.agent.status -eq 'online' -and $_.agent.blender_version } |
        Sort-Object { [long]$_.agent.last_seen_unix } -Descending |
        Select-Object -First 1
    if (-not $onlineAgentRow) {
        throw 'A paired online Asset Agent with a reported Blender version is required before creating the Blender-to-Bevy E2E job.'
    }
    $agent = $onlineAgentRow.agent

    $title = "CRAI Asset Pipeline E2E $($runId.Substring(0,12))"
    $brief = "Acceptance-only asset. Generate one simple low-poly test prop with clean topology, a single material, applied transforms, and a valid GLB export. This asset is disposable and exists only to verify the Blender, GLB validation, and linked Bevy reload pipeline. Do not create production content."
    $created = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-projects/$([Uri]::EscapeDataString($AssetProjectId))/jobs" -Body @{
        title = $title
        brief = $brief
        job_type = 'asset_pipeline_e2e'
        priority = 100
        parameters = @{
            blender_job_type = $BlenderJobType
            acceptance_run_id = $runId
            quality_profile = 'standard'
        }
    }
    if ($created.status -ne 200 -or -not $created.body.id) {
        throw "Asset Pipeline E2E job creation failed (HTTP $($created.status)): $($created.raw)"
    }
    $jobId = [string]$created.body.id

    $approved = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-projects/$([Uri]::EscapeDataString($AssetProjectId))/jobs/$([Uri]::EscapeDataString($jobId))/approve"
    if ($approved.status -ne 200 -or $approved.body.status -ne 'queued') {
        throw "Asset Pipeline E2E approval failed (HTTP $($approved.status)): $($approved.raw)"
    }
    $jobApproved = $true

    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $jobs = Invoke-CraiAssetApi -Method 'GET' -Path "/api/asset-projects/$([Uri]::EscapeDataString($AssetProjectId))/jobs"
        if ($jobs.status -ne 200) { throw "Unable to poll Asset Project jobs (HTTP $($jobs.status))." }
        $lastJob = @($jobs.body.items) | Where-Object { $_.id -eq $jobId } | Select-Object -First 1
        if (-not $lastJob) { throw 'Approved E2E job disappeared from the Asset Project job list.' }
        if ($lastJob.status -in @('succeeded','failed','cancelled')) {
            $terminal = $true
            break
        }
        Start-Sleep -Seconds $PollIntervalSeconds
    }
    if (-not $terminal) {
        throw "Asset Pipeline E2E exceeded timeout of $TimeoutSeconds seconds."
    }
    if ($lastJob.status -ne 'succeeded') {
        $detail = if ($lastJob.result -and $lastJob.result.error) { [string]$lastJob.result.error } else { "Job status: $($lastJob.status)" }
        throw "Asset Pipeline E2E failed: $detail"
    }

    $result = $lastJob.result
    $verification = $result.verification_report
    if ($result.success -ne $true -or $verification.success -ne $true) {
        throw 'Job reported success without a successful Bevy verification report.'
    }
    if ($verification.glb_validation.valid -ne $true) {
        throw 'Independent GLB container validation did not pass.'
    }
    if ([string]::IsNullOrWhiteSpace([string]$verification.bevy_version)) {
        throw 'Bevy reload report did not include the locked Bevy version.'
    }
    $outputs = @($result.output_files)
    if (-not ($outputs | Where-Object { $_ -match '(^|[\\/])asset\.blend$' })) {
        throw 'E2E result did not include the source asset.blend.'
    }
    if (-not ($outputs | Where-Object { $_ -match '\.glb$' })) {
        throw 'E2E result did not include a generated GLB.'
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    if ($jobId -and -not $terminal) {
        try {
            $cancelResult = Invoke-CraiAssetApi -Method 'POST' -Path "/api/asset-projects/$([Uri]::EscapeDataString($AssetProjectId))/jobs/$([Uri]::EscapeDataString($jobId))/cancel"
            if ($cancelResult.status -notin @(200, 202)) {
                throw "Cancel endpoint returned HTTP $($cancelResult.status): $($cancelResult.raw)"
            }
        } catch {
            $cancelFailure = "Unable to cancel unfinished acceptance job: $($_.Exception.Message)"
            $failure = if ($failure) { "$failure | $cancelFailure" } else { $cancelFailure }
        }
    }
    $client.Dispose()
    $handler.Dispose()
}

$status = if (-not $failure -and $terminal -and $lastJob.status -eq 'succeeded') { 'PASS' } else { 'FAIL' }
$verification = if ($lastJob -and $lastJob.result) { $lastJob.result.verification_report } else { $null }
$report = [ordered]@{
    schema_version = 1
    test = 'crai_asset_pipeline_blender_glb_bevy_e2e'
    run_id = $runId
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    asset_project_id = $AssetProjectId
    target_game_project_id = if ($project) { $project.target_project_id } else { $null }
    game_project_directory_label = if ($project) { $project.game_project_directory_label } else { $null }
    agent_id = if ($agent) { $agent.id } else { $null }
    agent_blender_version = if ($agent) { $agent.blender_version } else { $null }
    job_id = $jobId
    job_status = if ($lastJob) { $lastJob.status } else { $null }
    blender_job_type = $BlenderJobType
    glb_valid = if ($verification) { $verification.glb_validation.valid } else { $false }
    bevy_version = if ($verification) { $verification.bevy_version } else { $null }
    bevy_verification_success = if ($verification) { $verification.success } else { $false }
    output_files = if ($lastJob -and $lastJob.result) { @($lastJob.result.output_files) } else { @() }
    status = $status
    failure = $failure
    limitations = @(
        'This test creates and approves one disposable Asset Pipeline job and leaves its output artifacts in the selected Asset Project for inspection.',
        'The linked Bevy package must already have a Cargo.lock containing the required Bevy, bevy_gltf, and bevy_animation packages, and the Agent must have registered the linked directory; the Agent does not modify Cargo.toml or Cargo.lock.',
        'A successful job proves the paired Agent completed Blender generation, independent GLB validation, and the linked Bevy runtime reload harness. It does not prove arbitrary project gameplay behavior.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
$directory = Split-Path -Parent $destination
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Asset Pipeline E2E: $status"
Write-Host "Job: $jobId"
Write-Host "Report: $destination"
if ($status -ne 'PASS') {
    if ($failure) { Write-Error $failure }
    exit 2
}
