[CmdletBinding()]
param(
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [ValidateRange(5,900)][int]$TransitionTimeoutSeconds = 180,
    [ValidateRange(1,10)][int]$PollIntervalSeconds = 2,
    [switch]$AllowAlreadyFailover,
    [string]$ControlToken,
    [string]$OutputPath = '.\\artifacts\\runtime-failover.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
$uri = $BackendBaseUrl.TrimEnd('/') + '/api/runtime/status'
$headers = @{ Accept = 'application/json' }
if ($ControlToken) { $headers['x-crai-control-token'] = $ControlToken }

function Get-CraiRuntimeState {
    $status = Invoke-RestMethod -Method Get -Uri $uri -Headers $headers -TimeoutSec 10
    $profile = $status.runtime_profile
    if ($null -eq $profile) { throw 'Runtime status response does not contain runtime_profile.' }
    return [pscustomobject]@{
        sampled_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        failover_configured = [bool]$profile.failover_configured
        failover_active = [bool]$profile.failover_active
        active_runtime_url = [string]$status.runtime_url
        primary_runtime_url = [string]$status.primary_runtime_url
        active_model_id = [string]$status.model.name
        budget_status = [string]$profile.resource_budget.status
    }
}
function Wait-CraiRuntimeState([bool]$Expected,[string]$Stage,[int]$TimeoutSeconds,[System.Collections.Generic.List[object]]$Samples) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($watch.Elapsed.TotalSeconds -lt $TimeoutSeconds) {
        $state = Get-CraiRuntimeState
        $Samples.Add($state)
        Write-Host ("[{0}] failover_active={1}; model={2}; runtime={3}" -f $Stage,$state.failover_active,$state.active_model_id,$state.active_runtime_url)
        if ($state.failover_active -eq $Expected) { return $state }
        Start-Sleep -Seconds $PollIntervalSeconds
    }
    throw "Timed out waiting for failover_active=$Expected during stage '$Stage'."
}

$samples = [System.Collections.Generic.List[object]]::new()
$initial = Get-CraiRuntimeState
$samples.Add($initial)
if (-not $initial.failover_configured) { throw 'Failover is not configured. Configure the fallback URL and model before running this test.' }
if ($initial.failover_active -and -not $AllowAlreadyFailover) {
    throw 'Runtime is already in failover. Recover primary first or pass -AllowAlreadyFailover.'
}
Write-Host 'Failover acceptance monitor started.'
Write-Host 'Operator action required: stop or isolate the PRIMARY runtime only after this monitor is ready.'
Write-Host 'The script does not stop processes, change configuration, or modify runtime state.'

$activated = if ($initial.failover_active) {
    $initial
} else {
    Wait-CraiRuntimeState $true 'FAILOVER_ACTIVATION' $TransitionTimeoutSeconds $samples
}
Write-Host 'Fallback became active. Restore the PRIMARY runtime now.'
$recovered = Wait-CraiRuntimeState $false 'PRIMARY_RECOVERY' $TransitionTimeoutSeconds $samples

$transitions = @()
$previous = $null
foreach ($sample in $samples) {
    if ($null -ne $previous -and $sample.failover_active -ne $previous.failover_active) {
        $transitions += [pscustomobject]@{
            at_utc=$sample.sampled_at_utc
            from=$previous.failover_active
            to=$sample.failover_active
            active_runtime_url=$sample.active_runtime_url
            active_model_id=$sample.active_model_id
        }
    }
    $previous = $sample
}
$report = [ordered]@{
    schema_version=1
    test='runtime_failover_activation_and_recovery'
    result='PASS'
    started_at_utc=$initial.sampled_at_utc
    finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
    backend_status_uri=$uri
    failover_configured=$initial.failover_configured
    failover_activation_observed=$activated.failover_active
    primary_recovery_observed=(-not $recovered.failover_active)
    transition_count=$transitions.Count
    transitions=$transitions
    samples=$samples.ToArray()
    limitations=@(
        'Operator manually stops/restores the primary runtime; this script does not kill processes.',
        'This verifies RuntimeManager status transitions, not request continuity or output equivalence.',
        'Run a concurrent request soak separately to measure in-flight request behavior and latency.'
    )
}
$fullPath=[IO.Path]::GetFullPath($OutputPath)
$directory=[IO.Path]::GetDirectoryName($fullPath)
if ($directory) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $fullPath -Encoding UTF8
Write-Host "PASS: failover activation and primary recovery observed. Report: $fullPath"
