#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$CraiHome = $(if ($env:CRAI_HOME) { $env:CRAI_HOME } else { "D:\RYOMA-AI" })
)
$ErrorActionPreference = "Stop"
$source = Join-Path (Split-Path -Parent $PSScriptRoot) "bin\crai.ps1"
$bin = Join-Path $CraiHome "bin"
$target = Join-Path $bin "crai.ps1"
$legacy = Join-Path $bin "crai-legacy.ps1"
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw "Tracked launcher source not found: $source" }
if (-not (Test-Path -LiteralPath $bin -PathType Container)) { throw "CRAI bin directory not found: $bin" }
if ((Test-Path -LiteralPath $target -PathType Leaf) -and -not (Test-Path -LiteralPath $legacy -PathType Leaf)) {
    if ($PSCmdlet.ShouldProcess($target, "Preserve current launcher as crai-legacy.ps1")) {
        Copy-Item -LiteralPath $target -Destination $legacy
    }
}
if (-not (Test-Path -LiteralPath $legacy -PathType Leaf)) {
    throw "Existing launcher was not preserved. Expected $legacy. No deployment performed."
}
if ($PSCmdlet.ShouldProcess($target, "Deploy Git-tracked CRAI launcher")) {
    Copy-Item -LiteralPath $source -Destination $target -Force
    $sourceHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    $targetHash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
    if ($sourceHash -ne $targetHash) { throw "Deployed launcher hash mismatch." }
    Write-Host "CRAI launcher deployed successfully." -ForegroundColor Green
    Write-Host "Active launcher: $target"
    Write-Host "Preserved previous launcher: $legacy"
    Write-Host "SHA256: $targetHash"
}


# Route the interactive 'crai' command through the tracked launcher so that
# 'crai sync' cannot bypass its dependency lifecycle orchestration.
$profileCandidates = @()
if ($PROFILE -and $PROFILE.CurrentUserCurrentHost) { $profileCandidates += [string]$PROFILE.CurrentUserCurrentHost }
if ($PROFILE -and $PROFILE.CurrentUserAllHosts) { $profileCandidates += [string]$PROFILE.CurrentUserAllHosts }
$profilePath = $profileCandidates |
    Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
    Where-Object {
        Select-String -LiteralPath $_ -Pattern '(?im)^\s*function\s+(global:)?crai\b' -Quiet
    } |
    Select-Object -First 1
if (-not $profilePath) {
    $profilePath = if ($PROFILE -and $PROFILE.CurrentUserAllHosts) {
        [string]$PROFILE.CurrentUserAllHosts
    } else {
        Join-Path $HOME 'Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1'
    }
}
$profileMarker = '# CRAI_TRACKED_LAUNCHER_DISPATCH'
$profileBlock = @'

# CRAI_TRACKED_LAUNCHER_DISPATCH
function global:crai {
    if ([string]::IsNullOrWhiteSpace($env:CRAI_HOME)) {
        throw 'CRAI_HOME is not set. Set CRAI_HOME to the CRAI installation directory.'
    }
    $launcher = Join-Path $env:CRAI_HOME 'bin\crai.ps1'
    if (-not (Test-Path -LiteralPath $launcher -PathType Leaf)) {
        throw "Tracked CRAI launcher not found: $launcher. Run scripts\Install-CraiLauncher.ps1."
    }
    & $launcher @args
}
'@
if ($PSCmdlet.ShouldProcess($profilePath, 'Back up and route crai command through tracked launcher')) {
    $profileDirectory = Split-Path -Parent $profilePath
    if (-not (Test-Path -LiteralPath $profileDirectory -PathType Container)) {
        New-Item -ItemType Directory -Force -Path $profileDirectory | Out-Null
    }
    if (-not (Test-Path -LiteralPath $profilePath -PathType Leaf)) {
        New-Item -ItemType File -Force -Path $profilePath | Out-Null
    }
    $profileContent = Get-Content -LiteralPath $profilePath -Raw
    if ($profileContent -notmatch [regex]::Escape($profileMarker)) {
        $backupPath = "$profilePath.pre-crai-launcher.bak"
        if (-not (Test-Path -LiteralPath $backupPath -PathType Leaf)) {
            Copy-Item -LiteralPath $profilePath -Destination $backupPath
        }
        Add-Content -LiteralPath $profilePath -Value $profileBlock -Encoding UTF8
        Write-Host "PowerShell profile updated: $profilePath"
        Write-Host "Profile backup: $backupPath"
    } else {
        Write-Host "PowerShell profile already routes crai through the tracked launcher."
    }
}
