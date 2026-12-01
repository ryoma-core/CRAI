[CmdletBinding()]
param(
    [Parameter(Position=0)][ValidateSet('sync','help')][string]$Command = 'help',
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(60,86400)][int]$SyncTimeoutSec = 21600,
    [switch]$IncludeBevy,
    [string]$BevyVersion = 'v0.20.1',
    [switch]$RequireSecondaryEmbedding
)

$ErrorActionPreference = 'Stop'
switch ($Command.ToLowerInvariant()) {
    'sync' {
        $entry = Join-Path $PSScriptRoot 'scripts\Sync-CRAIKnowledge.ps1'
        if (-not (Test-Path -LiteralPath $entry -PathType Leaf)) { throw "Knowledge sync entry point not found: $entry" }
        $arguments = @{ BaseUrl = $BaseUrl; SyncTimeoutSec = $SyncTimeoutSec }
        if ($KnowledgeRoot) { $arguments.KnowledgeRoot = $KnowledgeRoot }
        if ($SourceRoot) { $arguments.SourceRoot = $SourceRoot }
        if ($IncludeBevy) { $arguments.IncludeBevy = $true; $arguments.BevyVersion = $BevyVersion }
        if ($RequireSecondaryEmbedding) { $arguments.RequireSecondaryEmbedding = $true }
        & $entry @arguments
        if (-not $?) { throw 'CRAI sync failed. Inspect the stage output above.' }
    }
    default {
        Write-Host 'CRAI commands:'
        Write-Host '  .\CRAI.ps1 sync    Collect sources and run incremental Knowledge Sync'
        Write-Host '  .\CRAI.ps1 sync -RequireSecondaryEmbedding    Require a second embedding model'
        Write-Host '  .\CRAI.ps1 sync -IncludeBevy    Include the pinned Bevy source/docs collector'
        Write-Host '  .\CRAI.ps1 help    Show this help'
    }
}
