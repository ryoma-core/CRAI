[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(60, 86400)][int]$SyncTimeoutSec = 86400,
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

# This entry point only synchronizes sources already present on disk.
# Download/clone operations are intentionally kept out of the Sync workflow.
if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "Knowledge SourceRoot does not exist: $SourceRoot. Collect missing sources explicitly before Sync."
}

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

    $base = $BaseUrl.TrimEnd('/')
    $embeddingStatus = Invoke-RestMethod -Method Get -Uri "$base/api/embedding/status" -TimeoutSec 15
    if ($embeddingStatus.provider_configured -ne $true) {
        throw 'Primary embedding provider is not configured in the running CRAI backend. Configure CRAI_EMBEDDING_URL and CRAI_EMBEDDING_MODEL before Sync.'
    }
    if ($embeddingStatus.secondary_embedding_configuration_valid -ne $true) {
        throw 'Secondary embedding configuration is incomplete. Set both CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL, or correct the backend configuration.'
    }
    if ($RequireSecondaryEmbedding -and $embeddingStatus.secondary_embedding_configured -ne $true) {
        throw 'A second embedding model was explicitly required. Configure CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL.'
    }

    $primaryProbeBody = @{ text = 'CRAI primary embedding preflight' } | ConvertTo-Json -Compress
    $primaryProbe = Invoke-RestMethod -Method Post -Uri "$base/api/embedding/test" -ContentType 'application/json' -Body $primaryProbeBody -TimeoutSec 70
    if ($primaryProbe.success -ne $true) { throw 'Primary embedding endpoint preflight failed.' }
    Write-Host ("Primary embedding endpoint ready: model={0}, dimensions={1}, elapsed_ms={2}" -f $primaryProbe.model, $primaryProbe.dimensions, $primaryProbe.elapsed_ms) -ForegroundColor Green

    if ($embeddingStatus.secondary_embedding_configured -eq $true) {
        $secondaryProbe = Invoke-RestMethod -Method Post -Uri "$base/api/embedding/secondary/test" -TimeoutSec 25
        if ($secondaryProbe.success -ne $true) { throw 'Secondary embedding endpoint preflight failed.' }
        Write-Host ("Secondary embedding endpoint ready: model={0}, dimensions={1}, elapsed_ms={2}" -f $secondaryProbe.model, $secondaryProbe.dimensions, $secondaryProbe.elapsed_ms) -ForegroundColor Green
    }

    $startedAt = Get-Date
    Write-Host '==================================================' -ForegroundColor Cyan
    Write-Host 'CRAI INCREMENTAL KNOWLEDGE SYNC' -ForegroundColor Cyan
    Write-Host "Started: $($startedAt.ToString('o'))"
    Write-Host "KnowledgeRoot: $KnowledgeRoot"
    Write-Host "SourceRoot: $SourceRoot"
    Write-Host "BaseUrl: $BaseUrl"
    Write-Host "SyncTimeoutSec: $SyncTimeoutSec"
    Write-Host 'Mode: existing local sources only; Incremental Generation; no downloads; no FullRebuild'
    Write-Host '==================================================' -ForegroundColor Cyan

    $syncUri = "$base/api/knowledge/sync"
    $result = Invoke-RestMethod -Method Post -Uri $syncUri -TimeoutSec $SyncTimeoutSec
    if ($result.success -ne $true) {
        throw 'CRAI incremental Knowledge Sync did not report success. Inspect the backend response and logs.'
    }

    $policySearch = Invoke-RestMethod -Method Post -Uri "$base/api/knowledge/search" -ContentType 'application/json' -Body (@{
        query = 'CRAI Agent Engineering Rules'
        top_k = 20
    } | ConvertTo-Json -Depth 5) -TimeoutSec 120
    $indexedPolicy = @($policySearch.results | Where-Object {
        $_.source_path -like '*CRAI-Policies*' -or $_.source_path -like '*AGENT_ENGINEERING_RULES.md*'
    } | Select-Object -First 1)
    if ($indexedPolicy.Count -eq 0) {
        throw 'Incremental sync succeeded, but the Agent Engineering Rules document was not found in active Knowledge Search.'
    }

    Write-Host "Indexed Agent policy verified: $($indexedPolicy[0].source_path)" -ForegroundColor Green
    $result | ConvertTo-Json -Depth 20
    $elapsed = (Get-Date) - $startedAt
    Write-Host "CRAI incremental Knowledge Sync completed in $([math]::Round($elapsed.TotalMinutes, 2)) minute(s)." -ForegroundColor Green
} catch {
    Write-Error "CRAI Knowledge Sync failed: $($_.Exception.Message)"
    throw
} finally {
    if ($null -ne $lock) { $lock.Dispose() }
}
