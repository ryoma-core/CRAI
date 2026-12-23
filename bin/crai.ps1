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
    [ValidateSet("1g", "2g", "4g", "8g")]
    [string]$ElasticsearchHeapSize = $(if ($env:CRAI_ELASTICSEARCH_HEAP_SIZE) { $env:CRAI_ELASTICSEARCH_HEAP_SIZE } else { "2g" }),
    [string]$BackendUrl = $(if ($env:CRAI_BACKEND_URL) { $env:CRAI_BACKEND_URL } else { "http://127.0.0.1:8080" })
)

$ErrorActionPreference = "Stop"
$ElasticsearchUrl = $ElasticsearchUrl.TrimEnd("/")
$ElasticsearchHome = if ($env:CRAI_ELASTICSEARCH_HOME) {
    $env:CRAI_ELASTICSEARCH_HOME
} else {
    Join-Path $env:LOCALAPPDATA "CRAI\Elasticsearch"
}
$ElasticsearchVersion = "9.6.0"
$ElasticsearchConfigRoot = Join-Path (Join-Path $ElasticsearchHome "elasticsearch-$ElasticsearchVersion") "config"
$ElasticsearchJvmOptionsDirectory = Join-Path $ElasticsearchConfigRoot "jvm.options.d"
$ElasticsearchCraiJvmOptionsPath = Join-Path $ElasticsearchJvmOptionsDirectory "crai-heap.options"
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

function Ensure-CraiElasticsearchHeapOptions {
    if (Test-Path -LiteralPath $ElasticsearchCraiJvmOptionsPath -PathType Leaf) {
        Write-Host "[CRAI] Preserving existing Elasticsearch JVM options: $ElasticsearchCraiJvmOptionsPath" -ForegroundColor DarkGray
        return
    }

    New-Item -ItemType Directory -Force -Path $ElasticsearchJvmOptionsDirectory | Out-Null
    @("-Xms$ElasticsearchHeapSize", "-Xmx$ElasticsearchHeapSize") |
        Set-Content -LiteralPath $ElasticsearchCraiJvmOptionsPath -Encoding ASCII
    Write-Host "[CRAI] Set Elasticsearch JVM heap to $ElasticsearchHeapSize (Xms=Xmx)." -ForegroundColor Cyan
}

function Start-CraiElasticsearch {
    Ensure-CraiElasticsearchHeapOptions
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

function Get-CraiServiceNames {
    param([ValidateSet('runtime', 'backend', 'web', 'all')][string]$Target = 'all')
    $runtime = @($(if ($env:CRAI_RUNTIME_SERVICE) { $env:CRAI_RUNTIME_SERVICE } else { 'CRAI-Runtime' }), $(if ($env:CRAI_EMBEDDING_SERVICE) { $env:CRAI_EMBEDDING_SERVICE } else { 'CRAI-Embedding' }))
    $backend = @($(if ($env:CRAI_BACKEND_SERVICE) { $env:CRAI_BACKEND_SERVICE } else { 'CRAI-Backend' }))
    $web = @($(if ($env:CRAI_WEB_SERVICE) { $env:CRAI_WEB_SERVICE } else { 'CRAI-Web' }))
    switch ($Target) { 'runtime' { return $runtime } 'backend' { return $backend } 'web' { return $web } default { return @($runtime + $backend + $web) } }
}

function Get-CraiSyncJob {
    try {
        $state = Invoke-RestMethod -Method Get -Uri ($BackendUrl.TrimEnd('/') + '/api/knowledge/sync/status') -TimeoutSec 3 -ErrorAction Stop
        return $state.job
    } catch {
        throw "Unable to verify Knowledge Sync state at $BackendUrl. Refusing lifecycle operation to protect Knowledge data. $($_.Exception.Message)"
    }
}

function Start-CraiServices {
    param([string]$Target)
    Start-CraiElasticsearch
    foreach ($name in (Get-CraiServiceNames -Target $Target)) {
        $service = Get-Service -Name $name -ErrorAction SilentlyContinue
        if (-not $service) { throw "Required CRAI service '$name' is not installed." }
        if ($service.Status -ne 'Running') {
            Write-Host "[CRAI] Starting $name..." -ForegroundColor Cyan
            Start-Service -Name $name -ErrorAction Stop
            (Get-Service -Name $name).WaitForStatus('Running', [TimeSpan]::FromSeconds(60))
        } else { Write-Host "[CRAI] $name already running." -ForegroundColor DarkGray }
    }
}

function Stop-CraiServices {
    param([string]$Target)
    $names = @(Get-CraiServiceNames -Target $Target)
    # Resolve the configured backend service name instead of assuming the
    # default literal. Custom CRAI_BACKEND_SERVICE must receive the same
    # Knowledge Sync protection as CRAI-Backend.
    $backendNames = @(Get-CraiServiceNames -Target 'backend')
    $includesBackend = @($names | Where-Object { $backendNames -contains $_ }).Count -gt 0
    if ($includesBackend) {
        # Shutdown must remain possible even when an older Backend cannot
        # acknowledge the newer batch-boundary pause protocol. Request pause
        # first, wait briefly, then let Windows service shutdown terminate the
        # remaining in-flight work. Checkpoints are retained by the pipeline.
        $job = $null
        try {
            $job = Get-CraiSyncJob
        } catch {
            Write-Warning "Could not read Knowledge Sync status. Continuing controlled CRAI service shutdown. $($_.Exception.Message)"
        }

        if ($job) {
            $syncStatus = [string]$job.status
            $terminalStatuses = @('completed', 'failed', 'paused', 'interrupted', 'cancelled', 'canceled')
            if ($syncStatus -eq 'running') {
                Write-Host "[CRAI] Requesting Knowledge Sync pause for job $($job.job_id) (stage=$($job.stage))..." -ForegroundColor Yellow
                try {
                    $pauseResult = Invoke-RestMethod -Method Post -Uri ($BackendUrl.TrimEnd('/') + '/api/knowledge/sync/pause') -TimeoutSec 15 -ErrorAction Stop
                    if ($pauseResult.success -eq $false) {
                        Write-Warning "Backend rejected the pause request. Continuing controlled service shutdown."
                    }
                } catch {
                    Write-Warning "Could not request Knowledge Sync pause. Continuing controlled service shutdown. $($_.Exception.Message)"
                }

                $pauseDeadline = [DateTime]::UtcNow.AddSeconds(60)
                do {
                    Start-Sleep -Seconds 2
                    try {
                        $job = Get-CraiSyncJob
                    } catch {
                        Write-Warning "Sync status became unavailable while stopping. Continuing service shutdown. $($_.Exception.Message)"
                        break
                    }
                    if (-not $job) {
                        Write-Warning "Sync job state disappeared while stopping. Continuing service shutdown."
                        break
                    }
                    $syncStatus = [string]$job.status
                    Write-Host ("[CRAI] Sync shutdown wait: {0} / {1}" -f $syncStatus, $job.stage) -ForegroundColor DarkGray
                    if ($syncStatus -in $terminalStatuses) {
                        break
                    }
                    if ([DateTime]::UtcNow -ge $pauseDeadline) {
                        Write-Warning "Knowledge Sync did not acknowledge pause within 60 seconds (job=$($job.job_id), stage=$($job.stage)). Proceeding with controlled service shutdown; durable checkpoints will be used for recovery."
                        break
                    }
                } while ($true)
            } elseif ($syncStatus -notin $terminalStatuses) {
                Write-Warning "Knowledge Sync is in state '$syncStatus' at stage '$($job.stage)'. Proceeding with controlled service shutdown."
            } elseif ($syncStatus -eq 'failed') {
                Write-Warning "Knowledge Sync is already failed: $($job.last_error). Proceeding with service shutdown."
            } else {
                Write-Host "[CRAI] Knowledge Sync state '$syncStatus'. Proceeding with service shutdown." -ForegroundColor Green
            }
        }
    }
    [array]::Reverse($names)
    foreach ($name in $names) {
        $service = Get-Service -Name $name -ErrorAction SilentlyContinue
        if (-not $service) { Write-Warning "CRAI service '$name' is not installed; skipping."; continue }
        if ($service.Status -ne 'Stopped') {
            Write-Host "[CRAI] Stopping $name..." -ForegroundColor Yellow
            Stop-Service -Name $name -ErrorAction Stop
            (Get-Service -Name $name).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
        } else { Write-Host "[CRAI] $name already stopped." -ForegroundColor DarkGray }
    }
}

function Show-CraiStatus {
    foreach ($name in (Get-CraiServiceNames -Target 'all')) {
        $service = Get-Service -Name $name -ErrorAction SilentlyContinue
        [pscustomobject]@{ Service = $name; Status = if ($service) { [string]$service.Status } else { 'NotInstalled' } }
    }
    $root = Test-ElasticsearchIdentity
    $health = Get-ElasticsearchHealth
    [pscustomobject]@{ Service = 'Elasticsearch'; Status = if ($root -and $health) { [string]$health.status } else { 'NotReady' }; Endpoint = $ElasticsearchUrl; Version = if ($root) { [string]$root.version.number } else { $null } }
    try {
        $job = Get-CraiSyncJob
        if ($job) { [pscustomobject]@{ Service = 'KnowledgeSync'; Status = [string]$job.status; Stage = [string]$job.stage; JobId = [string]$job.job_id } }
    } catch {
        [pscustomobject]@{ Service = 'KnowledgeSync'; Status = 'Unavailable'; Stage = $null; JobId = $null }
    }
}

function Show-CraiLogs {
    $paths = @((Join-Path $RuntimeRoot 'crai-backend.log'), (Join-Path $RuntimeRoot 'crai-backend-error.log'), (Join-Path $RuntimeRoot 'crai-embedding.log'), (Join-Path $RuntimeRoot 'crai-web.log'))
    foreach ($path in $paths) {
        if (Test-Path -LiteralPath $path -PathType Leaf) { Write-Host "`n===== $path =====" -ForegroundColor Cyan; Get-Content -LiteralPath $path -Tail 80 }
        else { Write-Host "[CRAI] Log not found: $path" -ForegroundColor DarkGray }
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
        Write-Host "  CRAI services are managed directly by this repository launcher."
        Write-Host "Elasticsearch 9.6.0 is started and health-checked before CRAI services."
        return
    }
    "start" { Start-CraiServices -Target $Service; return }
    "stop" { Stop-CraiServices -Target $Service; return }
    "restart" { Stop-CraiServices -Target $Service; Start-CraiServices -Target $Service; return }
    "status" { Show-CraiStatus | Format-Table -AutoSize; return }
    "logs" { Show-CraiLogs; return }
    "sync" {
        # Sync owns only the services it starts. Existing user sessions are never stopped.
        $startedServices = [Collections.Generic.List[string]]::new()
        $syncBase = $BackendUrl.TrimEnd("/")
        try {
            Start-CraiElasticsearch

            foreach ($serviceName in @("CRAI-Embedding", "CRAI-Backend")) {
                $serviceController = Get-Service -Name $serviceName -ErrorAction SilentlyContinue
                if (-not $serviceController) {
                    throw "Required Windows service '$serviceName' is not installed. Install CRAI services before running Sync."
                }
                if ($serviceController.Status -ne "Running") {
                    Write-Host "[CRAI] Starting $serviceName..." -ForegroundColor Cyan
                    Start-Service -Name $serviceName -ErrorAction Stop
                    $startedServices.Add($serviceName)
                } else {
                    Write-Host "[CRAI] Adopting already-running $serviceName." -ForegroundColor DarkGray
                }
            }

            $deadline = [DateTime]::UtcNow.AddMinutes(3)
            $backendReady = $false
            while ([DateTime]::UtcNow -lt $deadline) {
                try {
                    $null = Invoke-RestMethod -Uri "$syncBase/health" -Method Get -TimeoutSec 3 -ErrorAction Stop
                    $backendReady = $true
                    break
                } catch {
                    Start-Sleep -Seconds 2
                }
            }
            if (-not $backendReady) { throw "Backend did not become healthy within 3 minutes." }

            $embedding = Invoke-RestMethod -Uri "$syncBase/api/embedding/status" -Method Get -TimeoutSec 15 -ErrorAction Stop
            if ($embedding.provider_configured -ne $true) {
                throw "Embedding provider is not configured. Sync will not start."
            }
            $probe = Invoke-RestMethod -Uri "$syncBase/api/embedding/test" -Method Post -ContentType "application/json" -Body (@{ text = "CRAI sync preflight" } | ConvertTo-Json -Compress) -TimeoutSec 70 -ErrorAction Stop
            if ($probe.success -ne $true) { throw "Embedding endpoint preflight failed." }

            $current = Invoke-RestMethod -Uri "$syncBase/api/knowledge/sync/status" -Method Get -TimeoutSec 15 -ErrorAction Stop
            if ($current.job -and $current.job.status -eq "running") {
                $jobId = [string]$current.job.job_id
                Write-Host "[CRAI] Attaching to existing Sync job $jobId." -ForegroundColor Yellow
            } else {
                $result = Invoke-RestMethod -Uri "$syncBase/api/knowledge/sync/start" -Method Post -TimeoutSec 30 -ErrorAction Stop
                if ($result.success -ne $true -or -not $result.job_id) {
                    throw "Backend did not accept the Incremental Knowledge Sync request."
                }
                $jobId = [string]$result.job_id
            }

            Write-Host "[CRAI] Incremental Knowledge Sync running. Job=$jobId" -ForegroundColor Green
            $syncDeadline = [DateTime]::UtcNow.AddSeconds(86400)
            do {
                Start-Sleep -Seconds 10
                $state = Invoke-RestMethod -Uri "$syncBase/api/knowledge/sync/status" -Method Get -TimeoutSec 15 -ErrorAction Stop
                $job = $state.job
                if (-not $job -or [string]$job.job_id -ne $jobId) {
                    throw "Sync job identity changed while waiting. Expected=$jobId"
                }
                Write-Host ("[CRAI] Sync {0}: {1}" -f $job.status, $job.stage)
                if ($job.status -eq "failed") { throw "Knowledge Sync failed: $($job.last_error)" }
                if ($job.status -in @("paused", "interrupted")) {
                    throw "Knowledge Sync ended in state '$($job.status)' at stage '$($job.stage)'. Services will be stopped only if this command started them."
                }
                if ([DateTime]::UtcNow -ge $syncDeadline) {
                    throw "Timed out waiting for Sync job $jobId. The backend job may still be running; owned services will be left running to avoid interrupting it."
                }
            } while ($job.status -ne "completed")

            Write-Host "[CRAI] Knowledge Sync completed successfully." -ForegroundColor Green
            $job | ConvertTo-Json -Depth 16
        }
        finally {
            # Fail closed: if Sync status cannot be read, never stop services that
            # this invocation started because a backend job may still be active.
            $safeToStop = $false
            try {
                $latest = Invoke-RestMethod -Uri "$syncBase/api/knowledge/sync/status" -Method Get -TimeoutSec 5 -ErrorAction Stop
                $latestJob = $latest.job
                $safeToStop = (-not $latestJob) -or ($latestJob.status -in @("completed", "failed", "paused", "interrupted"))
            } catch {
                Write-Warning "Could not verify Sync state; leaving services started by this command online. $($_.Exception.Message)"
            }
            if ($safeToStop) {
                for ($index = $startedServices.Count - 1; $index -ge 0; $index--) {
                    $serviceName = $startedServices[$index]
                    try {
                        Stop-Service -Name $serviceName -ErrorAction Stop
                        Write-Host "[CRAI] Stopped owned service $serviceName." -ForegroundColor DarkGray
                    } catch {
                        Write-Warning "Could not stop owned service ${serviceName}: $($_.Exception.Message)"
                    }
                }
            } elseif ($startedServices.Count -gt 0) {
                Write-Warning "Sync may still be running; leaving services started by this command online to avoid interrupting it."
            }
            # Elasticsearch is deliberately retained as the local durable search datastore.
            # The current installation is a console-launched JVM, not a managed Windows
            # service; force-killing java.exe is unsafe and can interrupt shard recovery.
        }
        return
    }
    default { throw "Unsupported CRAI action: $Action" }
}
