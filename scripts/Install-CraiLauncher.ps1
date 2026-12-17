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
