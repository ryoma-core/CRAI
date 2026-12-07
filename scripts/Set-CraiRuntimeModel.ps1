[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = "Medium")]
param(
    [string]$ServiceName = "CRAI-Backend",
    [string]$ModelId = [Environment]::GetEnvironmentVariable("CRAI_TEXT_MODEL_ID", "User"),
    [string]$ModelWeightsMiB = [Environment]::GetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", "User"),
    [string]$MoeCacheMiB = [Environment]::GetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", "User"),
    [string]$MaxInFlight = [Environment]::GetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", "User"),
    [switch]$RestartBackend
)

$ErrorActionPreference = "Stop"

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "This script expects the 64-bit Windows service registry layout."
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run PowerShell as Administrator."
}

if ([string]::IsNullOrWhiteSpace($ModelId) -or $ModelId.Length -gt 256 -or $ModelId -match "[\x0d\x0a=]") {
    throw "ModelId must be a non-empty Router model ID of at most 256 characters."
}

[uint64]$parsedWeights = 0
if (-not [uint64]::TryParse($ModelWeightsMiB, [ref]$parsedWeights) -or $parsedWeights -le 0) {
    throw "ModelWeightsMiB must be a positive integer. Run Start-CraiModelRouter.ps1 first."
}

[uint64]$parsedMoeCache = 0
if ([string]::IsNullOrWhiteSpace($MoeCacheMiB)) {
    $MoeCacheMiB = "0"
}
if (-not [uint64]::TryParse($MoeCacheMiB, [ref]$parsedMoeCache)) {
    throw "MoeCacheMiB must be a non-negative integer."
}

[int]$parsedMaxInFlight = 1
if ([string]::IsNullOrWhiteSpace($MaxInFlight)) {
    $MaxInFlight = "1"
}
if (-not [int]::TryParse($MaxInFlight, [ref]$parsedMaxInFlight) -or $parsedMaxInFlight -lt 1 -or $parsedMaxInFlight -gt 16) {
    throw "MaxInFlight must be between 1 and 16."
}

$parametersPath = "HKLM:\SYSTEM\CurrentControlSet\Services\$ServiceName\Parameters"
if (-not (Test-Path -LiteralPath $parametersPath)) {
    throw "NSSM parameters were not found for $ServiceName at $parametersPath."
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = @()
if ($null -ne $current) {
    $entries = @($current)
}

$managedNames = @(
    "CRAI_TEXT_MODEL_ID",
    "CRAI_TEXT_MODEL_WEIGHTS_MIB",
    "CRAI_TEXT_MOE_CACHE_MIB",
    "CRAI_RUNTIME_MAX_IN_FLIGHT"
)
$updated = @($entries | Where-Object {
    $entry = [string]$_
    $separator = $entry.IndexOf("=")
    if ($separator -lt 1) {
        $true
    } else {
        $managedNames -notcontains $entry.Substring(0, $separator)
    }
})
$updated += "CRAI_TEXT_MODEL_ID=$ModelId"
$updated += "CRAI_TEXT_MODEL_WEIGHTS_MIB=$parsedWeights"
$updated += "CRAI_TEXT_MOE_CACHE_MIB=$parsedMoeCache"
$updated += "CRAI_RUNTIME_MAX_IN_FLIGHT=$parsedMaxInFlight"

if ($PSCmdlet.ShouldProcess($ServiceName, "Update unified Qwen4 model settings in NSSM AppEnvironmentExtra")) {
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null

    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", $ModelId, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$parsedWeights, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", [string]$parsedMoeCache, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", [string]$parsedMaxInFlight, "Machine")

    Write-Host "Unified Qwen4 model settings configured for $ServiceName."
    Write-Host "Model ID: $ModelId"
    Write-Host "Model weights: $parsedWeights MiB"
    Write-Host "MoE cache: $parsedMoeCache MiB"
    Write-Host "Max in-flight requests: $parsedMaxInFlight"
    Write-Host "Existing unrelated NSSM AppEnvironmentExtra entries were preserved."
}

if ($RestartBackend) {
    if ($PSCmdlet.ShouldProcess($ServiceName, "Restart Backend to load the updated model settings")) {
        Restart-Service -Name $ServiceName -Force -ErrorAction Stop
        Write-Host "$ServiceName restarted."
    }
} else {
    Write-Host "Restart $ServiceName manually to apply the updated service environment."
}
