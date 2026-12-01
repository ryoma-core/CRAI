[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [int]$SyncTimeoutSec = 21600,
    [switch]$IncludeBevy,
    [string]$BevyVersion = 'v0.20.1'
)

$ErrorActionPreference = 'Stop'
$collector = Join-Path $PSScriptRoot 'scripts\Download-CRAIIntelligenceKnowledge.ps1'
$sync = Join-Path $PSScriptRoot 'scripts\Download-EngineeringKnowledge.ps1'
foreach ($path in @($collector, $sync)) {
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Required CRAI Knowledge script not found: $path" }
}
if ($SyncTimeoutSec -lt 60 -or $SyncTimeoutSec -gt 86400) {
    throw 'SyncTimeoutSec must be between 60 and 86400 seconds.'
}

Write-Host '=== CRAI Knowledge: source collection ===' -ForegroundColor Cyan
$collectorArgs = @{ SkipExistingEngineering = $true }
if ($KnowledgeRoot) { $collectorArgs.KnowledgeRoot = $KnowledgeRoot }
if ($SourceRoot) { $collectorArgs.SourceRoot = $SourceRoot }
& $collector @collectorArgs
if ($LASTEXITCODE -ne 0) { throw "Advanced source collection failed with exit code $LASTEXITCODE" }

Write-Host '=== CRAI Knowledge: incremental collection + sync ===' -ForegroundColor Cyan
$syncArgs = @{ BaseUrl = $BaseUrl; Sync = $true; SyncTimeoutSec = $SyncTimeoutSec }
if ($KnowledgeRoot) { $syncArgs.KnowledgeRoot = $KnowledgeRoot }
if ($SourceRoot) { $syncArgs.SourceRoot = $SourceRoot }
if ($IncludeBevy) { $syncArgs.IncludeBevy = $true; $syncArgs.BevyVersion = $BevyVersion }
& $sync @syncArgs
if ($LASTEXITCODE -ne 0) { throw "Incremental Knowledge Sync failed with exit code $LASTEXITCODE" }

Write-Host 'CRAI Knowledge sync orchestration completed.' -ForegroundColor Green
