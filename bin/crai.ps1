#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet("start", "stop", "restart", "status", "logs", "sync", "help",
        "git_fetch", "git_sync_status", "git_pull", "git_push",
        "git_status", "git_log", "git_diff", "git_diff_staged", "git_branch", "git_commit")]
    [string]$Action = "help",

    [Parameter(Position = 1)]
    [ValidateSet("runtime", "backend", "web", "all")]
    [string]$Service = "all",

    [string]$ElasticsearchUrl = $(if ($env:CRAI_ELASTICSEARCH_URL) { $env:CRAI_ELASTICSEARCH_URL } else { "http://127.0.0.1:9200" }),
    [ValidateRange(30, 600)]
    [int]$ElasticsearchStartupTimeoutSec = 180,
    [string]$LegacyLauncher = (Join-Path $PSScriptRoot "crai-legacy.ps1")
)

$ErrorActionPreference = "Stop"
$ElasticsearchUrl = $ElasticsearchUrl.TrimEnd("/")
$ElasticsearchHome = if ($env:CRAI_ELASTICSEARCH_HOME) {
    $env:CRAI_ELASTICSEARCH_HOME
} else {
    Join-Path $env:LOCALAPPDATA "CRAI\Elasticsearch"
}
$ElasticsearchVersion = "9.6.0"
$ElasticsearchBatch = Join-Path (Join-Path $ElasticsearchHome "elasticsearch-$ElasticsearchVersion") "bin\elasticsearch.bat"
$RuntimeRoot = if ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "runtime" } else { Join-Path $env:LOCALAPPDATA "CRAI\runtime" }
$ElasticsearchStdout = Join-Path $RuntimeRoot "elasticsearch.stdout.log"
$ElasticsearchStderr = Join-Path $RuntimeRoot "elasticsearch.stderr.log"
$ElasticsearchPidFile = Join-Path $RuntimeRoot "elasticsearch-launcher.pid"

function Get-ElasticsearchHealth {
    try {
        return Invoke-RestMethod -Method Get -Uri "$ElasticsearchUrl/_cluster/health" -TimeoutSec 3 -ErrorAction Stop
    }
    catch {
        return $null
    }
}

function Test-ElasticsearchIdentity {
    try {
        $root = Invoke-RestMethod -Method Get -Uri "$ElasticsearchUrl/" -TimeoutSec 3 -ErrorAction Stop
        if ($root.version.number -ne $ElasticsearchVersion -or $root.tagline -ne "You Know, for Search") {
            throw "The listener at $ElasticsearchUrl is not the expected Elasticsearch $ElasticsearchVersion instance."
        }
        return $root
    }
    catch {
        if ($_.Exception.Message -like "The listener at*") { throw }
        return $null
    }
}

function Start-CraiElasticsearch {
    $existing = Test-ElasticsearchIdentity
    if ($existing) {
        $health = Get-ElasticsearchHealth
        if (-not $health -or $health.status -notin @("green", "yellow")) {
            throw "Elasticsearch responds but cluster health is not ready. Refusing to start CRAI. Endpoint=$ElasticsearchUrl"
        }
        Write-Host ("[CRAI] Elasticsearch already healthy: v{0}, {1}, nodes={2}" -f $existing.version.number, $health.status, $health.number_of_nodes) -ForegroundColor Green
        return
    }

    $uri = [Uri]$ElasticsearchUrl
    $port = $uri.Port
    $listener = Get-NetTCPConnection -LocalPort $port -State Listen -ErrorAction SilentlyContinue
    if ($listener) {
        throw "TCP port $port is occupied but does not identify as Elasticsearch $ElasticsearchVersion. No process was terminated."
    }
    if (-not (Test-Path -LiteralPath $ElasticsearchBatch -PathType Leaf)) {
        throw "Elasticsearch launcher not found: $ElasticsearchBatch. Install Elasticsearch first; no download or data reset is performed by crai start."
    }

    New-Item -ItemType Directory -Force -Path $RuntimeRoot | Out-Null
    $startInfo = @{
        FilePath = $env:ComSpec
        ArgumentList = @("/d", "/c", ('"' + $ElasticsearchBatch + '"'))
        WorkingDirectory = Split-Path -Parent (Split-Path -Parent $ElasticsearchBatch)
        WindowStyle = "Hidden"
        PassThru = $true
        RedirectStandardOutput = $ElasticsearchStdout
        RedirectStandardError = $ElasticsearchStderr
    }
    $process = Start-Process @startInfo
    Set-Content -LiteralPath $ElasticsearchPidFile -Value $process.Id -Encoding ASCII

    Write-Host "[CRAI] Starting Elasticsearch $ElasticsearchVersion (PID=$($process.Id))..."
    $deadline = [DateTime]::UtcNow.AddSeconds($ElasticsearchStartupTimeoutSec)
    $lastHealth = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        $process.Refresh()
        if ($process.HasExited) {
            Remove-Item -LiteralPath $ElasticsearchPidFile -Force -ErrorAction SilentlyContinue
            throw "Elasticsearch launcher exited before readiness (exit=$($process.ExitCode)). Logs: $ElasticsearchStdout ; $ElasticsearchStderr"
        }
        $identity = Test-ElasticsearchIdentity
        if ($identity) {
            $lastHealth = Get-ElasticsearchHealth
            if ($lastHealth -and $lastHealth.status -in @("green", "yellow")) {
                Write-Host ("[CRAI] Elasticsearch ready: {0}, nodes={1}" -f $lastHealth.status, $lastHealth.number_of_nodes) -ForegroundColor Green
                return
            }
        }
        Start-Sleep -Seconds 2
    }
    throw "Elasticsearch did not become healthy within $ElasticsearchStartupTimeoutSec seconds. Last health=$($lastHealth.status). Logs: $ElasticsearchStdout ; $ElasticsearchStderr"
}

function Invoke-LegacyLauncher {
    param([string[]]$Arguments)
    if (-not (Test-Path -LiteralPath $LegacyLauncher -PathType Leaf)) {
        throw "Legacy CRAI launcher not found: $LegacyLauncher. Run scripts\Install-CraiLauncher.ps1 to preserve and register the existing launcher."
    }
    & $LegacyLauncher @Arguments
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
        throw "Legacy CRAI launcher failed with exit code $LASTEXITCODE."
    }
}

switch ($Action) {
    "help" {
        Write-Host "CRAI commands:"
        Write-Host "  crai start [all|runtime|backend|web]"
        Write-Host "  crai stop [all|runtime|backend|web]"
        Write-Host "  crai restart [all|runtime|backend|web]"
        Write-Host "  crai status"
        Write-Host "  crai logs"
        Write-Host "  crai sync"
        Write-Host "  crai git_status | git_log | git_diff | git_fetch | git_pull | git_push"
        Write-Host "Elasticsearch 9.6.0 is started and health-checked before CRAI services."
        return
    }
    "start" {
        Start-CraiElasticsearch
        Invoke-LegacyLauncher -Arguments @("start", $Service)
        return
    }
    "restart" {
        Invoke-LegacyLauncher -Arguments @("stop", $Service)
        Start-CraiElasticsearch
        Invoke-LegacyLauncher -Arguments @("start", $Service)
        return
    }
    "status" {
        Invoke-LegacyLauncher -Arguments @("status", $Service)
        $root = Test-ElasticsearchIdentity
        $health = Get-ElasticsearchHealth
        if ($root -and $health) {
            [pscustomobject]@{
                Service = "Elasticsearch"
                Version = $root.version.number
                Endpoint = $ElasticsearchUrl
                Health = $health.status
                Nodes = $health.number_of_nodes
                ActiveShards = $health.active_shards
            } | Format-List
        } else {
            Write-Host "Elasticsearch: NOT READY ($ElasticsearchUrl)" -ForegroundColor Yellow
        }
        return
    }
    "sync" {
        Start-CraiElasticsearch
        try {
            $null = Invoke-RestMethod -Uri "http://127.0.0.1:8080/health" -Method Get -TimeoutSec 5 -ErrorAction Stop
        } catch {
            throw "Backend unavailable. Run 'crai start' first."
        }
        Write-Host "[OK] Backend and Elasticsearch are ready." -ForegroundColor Green
        Write-Host "[INFO] Starting explicit Incremental Sync..." -ForegroundColor Cyan
        $result = Invoke-RestMethod -Uri "http://127.0.0.1:8080/api/knowledge/sync" -Method Post -TimeoutSec 0 -ErrorAction Stop
        $result | ConvertTo-Json -Depth 12
        return
    }
    default {
        # Preserve all established stop/log/Git command behavior in the existing launcher.
        Invoke-LegacyLauncher -Arguments @($Action, $Service)
        return
    }
}
