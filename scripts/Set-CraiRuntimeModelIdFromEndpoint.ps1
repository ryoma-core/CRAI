#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$RuntimeUrl = 'http://127.0.0.1:8081',
    [string]$BackendService = 'CRAI-Backend',
    [string]$NssmPath = 'C:\Program Files\CRAI\nssm\nssm.exe',
    [string]$ExpectedModelDirectory = 'Qwen4-35B-A3B',
    [switch]$RestartBackend
)

$ErrorActionPreference = 'Stop'
$RuntimeUrl = $RuntimeUrl.TrimEnd('/')
$parametersPath = "HKLM:\SYSTEM\CurrentControlSet\Services\$BackendService\Parameters"

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run PowerShell as Administrator.'
}
if (-not (Test-Path -LiteralPath $NssmPath -PathType Leaf)) {
    throw "NSSM executable not found: $NssmPath"
}
if (-not (Test-Path -LiteralPath $parametersPath)) {
    throw "NSSM Parameters registry key not found: $parametersPath"
}

# Static llama-server exposes the actual loaded model ID via /v1/models.
# Never substitute a friendly display name: the ID must be accepted by the
# exact runtime endpoint that will receive generation requests.
$modelsResponse = Invoke-RestMethod -Method Get -Uri "$RuntimeUrl/v1/models" -TimeoutSec 15
$models = @($modelsResponse.data)
if ($models.Count -eq 0) {
    throw "Runtime returned no models at $RuntimeUrl/v1/models. Backend settings were not changed."
}
$matches = @($models | Where-Object {
    $id = [string]$_.id
    if ([string]::IsNullOrWhiteSpace($id)) { return $false }
    $normalized = $id.Replace('/', '\')
    $normalized -match ("(?i)(^|\\)" + [regex]::Escape($ExpectedModelDirectory) + "(\\|$)")
})
if ($matches.Count -ne 1) {
    $ids = @($models | ForEach-Object { [string]$_.id }) -join ', '
    throw "Expected exactly one loaded model under '$ExpectedModelDirectory', found $($matches.Count). Discovered IDs: [$ids]. Backend settings were not changed."
}
$modelId = [string]$matches[0].id
if ([string]::IsNullOrWhiteSpace($modelId) -or $modelId.Length -gt 1024 -or $modelId -match '[\r\n=]') {
    throw "Runtime returned an invalid model ID. Backend settings were not changed."
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = @()
if ($null -ne $current) { $entries = @($current) }
$updated = @($entries | Where-Object {
    $entry = [string]$_
    $separator = $entry.IndexOf('=')
    $separator -lt 1 -or $entry.Substring(0, $separator) -ne 'CRAI_TEXT_MODEL_ID'
})
$updated += "CRAI_TEXT_MODEL_ID=$modelId"

Write-Host "Runtime endpoint: $RuntimeUrl"
Write-Host "Verified loaded model ID: $modelId" -ForegroundColor Green
Write-Host "Backend service: $BackendService"
Write-Host 'Unrelated NSSM environment entries will be preserved.'

if ($PSCmdlet.ShouldProcess($BackendService, "Set CRAI_TEXT_MODEL_ID to the exact loaded runtime ID")) {
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null
    [Environment]::SetEnvironmentVariable('CRAI_TEXT_MODEL_ID', $modelId, 'Machine')
}

$readBack = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra).AppEnvironmentExtra
$effective = @($readBack | Where-Object { $_ -like 'CRAI_TEXT_MODEL_ID=*' })
if ($effective.Count -ne 1 -or $effective[0] -cne "CRAI_TEXT_MODEL_ID=$modelId") {
    throw 'NSSM environment read-back did not match the verified runtime model ID.'
}
Write-Host "Read-back: $($effective[0])" -ForegroundColor Green

if ($RestartBackend) {
    if ($PSCmdlet.ShouldProcess($BackendService, 'Restart Backend to apply verified runtime model ID')) {
        Restart-Service -Name $BackendService -Force -ErrorAction Stop
        Write-Host 'Backend restarted. Verify /api/runtime/status and perform a short chat request.'
    }
} else {
    Write-Host 'Backend was not restarted. Run: crai restart backend'
}
