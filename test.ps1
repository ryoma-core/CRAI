[CmdletBinding()]
param([switch]$SkipFrontendInstall)
$ErrorActionPreference = 'Stop'
$entry = Join-Path $PSScriptRoot 'Update-CRAI.ps1'
if (-not (Test-Path -LiteralPath $entry -PathType Leaf)) { throw "CRAI validation entry point not found: $entry" }
$forward = @('-Test', 'All')
if ($SkipFrontendInstall) { $forward += '-SkipFrontendInstall' }
& $entry @forward
exit $LASTEXITCODE
