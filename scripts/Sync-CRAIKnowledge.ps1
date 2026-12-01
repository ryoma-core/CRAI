[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(60, 86400)][int]$SyncTimeoutSec = 86400,
    [switch]$IncludeBevy,
    [string]$BevyVersion = 'v0.20.1',
    [switch]$RequireSecondaryEmbedding
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'Continue'

if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    $KnowledgeRoot = if ($env:CRAI_KNOWLEDGE_DIR) { $env:CRAI_KNOWLEDGE_DIR } else { 'D:\RYOMA-AI\Knowledge' }
}
$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
if ([string]::IsNullOrWhiteSpace($SourceRoot)) {
    $SourceRoot = if ($env:CRAI_KNOWLEDGE_SOURCE_DIR) { $env:CRAI_KNOWLEDGE_SOURCE_DIR } else { Join-Path $KnowledgeRoot 'Sources' }
}
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)

$collector = Join-Path $PSScriptRoot 'Download-CRAIIntelligenceKnowledge.ps1'
$incrementalSync = Join-Path $PSScriptRoot 'Download-EngineeringKnowledge.ps1'
foreach ($required in @($collector, $incrementalSync)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Required Knowledge script not found: $required"
    }
}

# Serialize local sync runs for this Knowledge root. The lock is automatically
# released by the OS if PowerShell exits unexpectedly.
$stateRoot = Join-Path $KnowledgeRoot 'State'
New-Item -ItemType Directory -Force -Path $stateRoot | Out-Null
$lockPath = Join-Path $stateRoot 'sync-orchestrator.lock'
$lock = $null

try {
    try {
        $lock = [IO.File]::Open($lockPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    } catch {
        throw "A CRAI Knowledge sync is already running for '$KnowledgeRoot'. Lock: $lockPath"
    }

    # Verify model configuration before downloading or touching the active generation.
    $base = $BaseUrl.TrimEnd('/')
    $embeddingStatus = Invoke-RestMethod -Method Get -Uri "$base/api/embedding/status" -TimeoutSec 15
    if ($embeddingStatus.provider_configured -ne $true) {
        throw 'Primary embedding provider is not configured in the running CRAI backend. Configure CRAI_EMBEDDING_URL and CRAI_EMBEDDING_MODEL before Sync.'
    }
    if ($embeddingStatus.secondary_embedding_configuration_valid -ne $true) {
        throw 'Secondary embedding configuration is incomplete. Set both CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL.'
    }
    if ($RequireSecondaryEmbedding -and $embeddingStatus.secondary_embedding_configured -ne $true) {
        throw 'A second embedding model was explicitly required. Configure CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL.'
    }
    if ($embeddingStatus.secondary_embedding_configured -eq $true) {
        Write-Host ("Embedding preflight: primary={0}, secondary={1}, secondary_artifact_active={2}" -f $embeddingStatus.provider_model, $embeddingStatus.secondary_embedding_model, $embeddingStatus.secondary_embedding_artifact_ready) -ForegroundColor Green
    } else {
        Write-Warning 'Only the primary embedding model is configured. The Generation LLM consumes retrieved chunks at query time; it is not a second embedding model. Configure CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL to enable a second embedding pass.'
    }

    # Verify that the configured endpoints actually answer before collecting
    # repositories or starting a potentially long Generation build.
    $primaryProbeBody = @{ text = 'CRAI primary embedding preflight' } | ConvertTo-Json -Compress
    $primaryProbe = Invoke-RestMethod -Method Post -Uri "$base/api/embedding/test" -ContentType 'application/json' -Body $primaryProbeBody -TimeoutSec 70
    if ($primaryProbe.success -ne $true) { throw 'Primary embedding endpoint preflight failed.' }
    Write-Host ("Primary embedding endpoint ready: model={0}, dimensions={1}, elapsed_ms={2}" -f $primaryProbe.model, $primaryProbe.dimensions, $primaryProbe.elapsed_ms) -ForegroundColor Green

    if ($embeddingStatus.secondary_embedding_configured -eq $true) {
        $secondaryProbe = Invoke-RestMethod -Method Post -Uri "$base/api/embedding/secondary/test" -TimeoutSec 25
        if ($secondaryProbe.success -ne $true) { throw 'Secondary embedding endpoint preflight failed.' }
        Write-Host ("Secondary embedding endpoint ready: model={0}, dimensions={1}, elapsed_ms={2}" -f $secondaryProbe.model, $secondaryProbe.dimensions, $secondaryProbe.elapsed_ms) -ForegroundColor Green
    } elseif ($RequireSecondaryEmbedding) {
        throw 'Secondary embedding endpoint is required but not configured.'
    }

    $startedAt = Get-Date
    Write-Host '==================================================' -ForegroundColor Cyan
    Write-Host 'CRAI UNIFIED KNOWLEDGE SYNC' -ForegroundColor Cyan
    Write-Host "Started: $($startedAt.ToString('o'))"
    Write-Host "KnowledgeRoot: $KnowledgeRoot"
    Write-Host "SourceRoot: $SourceRoot"
    Write-Host "BaseUrl: $BaseUrl"
    Write-Host "SyncTimeoutSec: $SyncTimeoutSec"
    Write-Host 'Mode: safe collection + existing Incremental Generation pipeline'
    Write-Host '==================================================' -ForegroundColor Cyan

    # Stage 1: collect the advanced/new source groups only. The legacy collector
    # is skipped here because Stage 2 runs it once with the established Sync path.
    Write-Host '[1/3] Collecting and classifying advanced Knowledge sources...' -ForegroundColor Yellow
    $collectorArgs = @{
        KnowledgeRoot = $KnowledgeRoot
        SourceRoot = $SourceRoot
        SkipExistingEngineering = $true
    }
    & $collector @collectorArgs
    if (-not $?) { throw 'Advanced Knowledge source collection failed.' }

    # Stage 2 + 3: refresh existing Engineering sources, write policy manifests,
    # then invoke the established bounded Incremental Sync. No FullRebuild.
    Write-Host '[2/3] Refreshing existing Engineering sources and policy documents...' -ForegroundColor Yellow
    Write-Host '[3/3] Running bounded Incremental Knowledge Sync...' -ForegroundColor Yellow
    $syncArgs = @{
        KnowledgeRoot = $KnowledgeRoot
        SourceRoot = $SourceRoot
        BaseUrl = $BaseUrl
        SyncTimeoutSec = $SyncTimeoutSec
        Sync = $true
    }
    if ($IncludeBevy) {
        $syncArgs.IncludeBevy = $true
        $syncArgs.BevyVersion = $BevyVersion
    }
    & $incrementalSync @syncArgs
    if (-not $?) { throw 'Incremental Knowledge Sync failed. Inspect the backend response and logs.' }

    $elapsed = (Get-Date) - $startedAt
    Write-Host "CRAI unified Knowledge Sync completed in $([math]::Round($elapsed.TotalMinutes, 2)) minute(s)." -ForegroundColor Green
} catch {
    Write-Error "CRAI unified Knowledge Sync failed: $($_.Exception.Message)"
    throw
} finally {
    if ($null -ne $lock) { $lock.Dispose() }
}
