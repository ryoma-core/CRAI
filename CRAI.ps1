[CmdletBinding()]
param(
    [Parameter(Position=0)][ValidateSet('sync','help')][string]$Command = 'help',
    [Parameter(ValueFromRemainingArguments=$true)][string[]]$RemainingArgs
)

$ErrorActionPreference = 'Stop'
switch ($Command.ToLowerInvariant()) {
    'sync' {
        $entry = Join-Path $PSScriptRoot 'scripts\Sync-CRAIKnowledge.ps1'
        if (-not (Test-Path -LiteralPath $entry -PathType Leaf)) { throw "Knowledge sync entry point not found: $entry" }
        & $entry @RemainingArgs
        if ($LASTEXITCODE -ne 0) { throw "CRAI sync failed with exit code $LASTEXITCODE" }
    }
    default {
        Write-Host 'CRAI commands:'
        Write-Host '  .\CRAI.ps1 sync    Collect sources and run incremental Knowledge Sync'
        Write-Host '  .\CRAI.ps1 help    Show this help'
    }
}
