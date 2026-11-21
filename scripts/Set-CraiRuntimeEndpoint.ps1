[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$RuntimeUrl = "http://127.0.0.1:8083",
    [switch]$RestartBackend
)

$ErrorActionPreference = "Stop"
$serviceName = "CRAI-Backend"
$parametersPath = "HKLM:\\SYSTEM\\CurrentControlSet\\Services\\$serviceName\\Parameters"

if (-not [Environment]::Is64BitOperatingSystem) {
    throw "This script expects the 64-bit Windows service registry layout."
}
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run PowerShell as Administrator."
}
if (-not (Test-Path -LiteralPath $parametersPath)) {
    throw "NSSM parameters were not found for $serviceName at $parametersPath."
}
if ($RuntimeUrl -notmatch '^https?://[^/]+(?::\d+)?/?$') {
    throw "RuntimeUrl must be an HTTP(S) origin, for example http://127.0.0.1:8083."
}
$RuntimeUrl = $RuntimeUrl.TrimEnd('/')

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = @()
if ($null -ne $current) { $entries = @($current) }
$updated = @($entries | Where-Object { $_ -notmatch '^CRAI_RUNTIME_URL=' })
$updated += "CRAI_RUNTIME_URL=$RuntimeUrl"

if ($PSCmdlet.ShouldProcess($serviceName, "Set CRAI_RUNTIME_URL to $RuntimeUrl in NSSM AppEnvironmentExtra")) {
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null
    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_URL", $RuntimeUrl, "Machine")
    Write-Host "CRAI_RUNTIME_URL configured: $RuntimeUrl"
    Write-Host "Existing NSSM AppEnvironmentExtra entries were preserved."
}

if ($RestartBackend) {
    if ($PSCmdlet.ShouldProcess($serviceName, "Restart backend service to load the new environment")) {
        Restart-Service -Name $serviceName -Force
        Write-Host "$serviceName restarted."
    }
} else {
    Write-Host "Restart CRAI-Backend manually to apply the new endpoint."
}
