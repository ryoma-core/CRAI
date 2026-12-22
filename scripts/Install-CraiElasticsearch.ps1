#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateSet("Install", "Start", "Status")]
    [string]$Action = "Install",
    [ValidatePattern("^\d+\.\d+\.\d+$")]
    [string]$Version = "9.6.0",
    [string]$InstallRoot = $(if ($env:CRAI_ELASTICSEARCH_HOME) {
        $env:CRAI_ELASTICSEARCH_HOME
    } else {
        Join-Path $env:LOCALAPPDATA "CRAI\Elasticsearch"
    }),
    [ValidateSet("1g", "2g", "4g", "8g")]
    [string]$HeapSize = $(if ($env:CRAI_ELASTICSEARCH_HEAP_SIZE) { $env:CRAI_ELASTICSEARCH_HEAP_SIZE } else { "2g" }),
    [switch]$ForceDownload,
    [switch]$ForceHeapOptions
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$InstallRoot = [IO.Path]::GetFullPath($InstallRoot)
$EsHome = Join-Path $InstallRoot "elasticsearch-$Version"
$EsBatch = Join-Path $EsHome "bin\elasticsearch.bat"
$ConfigPath = Join-Path $EsHome "config\elasticsearch.yml"
$JvmOptionsDirectory = Join-Path $EsHome "config\jvm.options.d"
$CraiJvmOptionsPath = Join-Path $JvmOptionsDirectory "crai-heap.options"
$DataRoot = Join-Path $InstallRoot "data"
$LogsRoot = Join-Path $InstallRoot "logs"
$Endpoint = "http://127.0.0.1:9200"
$ArchiveName = "elasticsearch-$Version-windows-x86_64.zip"
$DownloadUri = "https://artifacts.elastic.co/downloads/elasticsearch/$ArchiveName"

function Write-Step([string]$Message) {
    Write-Host "[CRAI-ELASTICSEARCH] $Message" -ForegroundColor Cyan
}

function Test-Elasticsearch {
    try {
        $response = Invoke-RestMethod -Method Get -Uri $Endpoint -TimeoutSec 3
        return $response
    }
    catch {
        return $null
    }
}

function Set-CraiJvmHeapOptions {
    New-Item -ItemType Directory -Force -Path $JvmOptionsDirectory | Out-Null

    if ((Test-Path -LiteralPath $CraiJvmOptionsPath -PathType Leaf) -and -not $ForceHeapOptions) {
        Write-Step "Existing CRAI JVM heap options were preserved: $CraiJvmOptionsPath"
        return
    }

    if (Test-Path -LiteralPath $CraiJvmOptionsPath -PathType Leaf) {
        $backupPath = "$CraiJvmOptionsPath.backup-$((Get-Date).ToString('yyyyMMdd-HHmmss'))"
        Copy-Item -LiteralPath $CraiJvmOptionsPath -Destination $backupPath
        Write-Step "Previous CRAI JVM options backed up to $backupPath"
    }

    @("-Xms$HeapSize", "-Xmx$HeapSize") |
        Set-Content -LiteralPath $CraiJvmOptionsPath -Encoding ASCII
    Write-Step "Configured Elasticsearch JVM heap: Xms=$HeapSize, Xmx=$HeapSize"
}

function Set-CraiEnvironment {
    [Environment]::SetEnvironmentVariable("CRAI_ELASTICSEARCH_URL", $Endpoint, "User")
    [Environment]::SetEnvironmentVariable("CRAI_ELASTICSEARCH_REQUIRED", "true", "User")
    [Environment]::SetEnvironmentVariable("CRAI_ELASTICSEARCH_INDEX_PREFIX", "crai-workspace-v1", "User")
    [Environment]::SetEnvironmentVariable("CRAI_COGNITIVE_WORKSPACE_TTL_SECS", "21600", "User")

    $env:CRAI_ELASTICSEARCH_URL = $Endpoint
    $env:CRAI_ELASTICSEARCH_REQUIRED = "true"
    $env:CRAI_ELASTICSEARCH_INDEX_PREFIX = "crai-workspace-v1"
    $env:CRAI_COGNITIVE_WORKSPACE_TTL_SECS = "21600"
}

function Install-Elasticsearch {
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw "CRAI Elasticsearch installation requires 64-bit Windows."
    }

    New-Item -ItemType Directory -Force -Path $InstallRoot, $DataRoot, $LogsRoot | Out-Null

    if (-not (Test-Path -LiteralPath $EsBatch -PathType Leaf) -or $ForceDownload) {
        $archive = Join-Path $InstallRoot $ArchiveName
        $staging = Join-Path $InstallRoot (".install-" + [guid]::NewGuid().ToString("N"))
        $free = (Get-PSDrive -Name ([IO.Path]::GetPathRoot($InstallRoot).Substring(0, 1))).Free
        if ($free -lt 5GB) {
            throw ("At least 5 GiB of free space is required. Available: {0:N2} GiB." -f ($free / 1GB))
        }

        try {
            Write-Step "Downloading official Elasticsearch $Version Windows archive..."
            Invoke-WebRequest -Uri $DownloadUri -OutFile $archive -UseBasicParsing
            if ((Get-Item -LiteralPath $archive).Length -lt 100MB) {
                throw "Downloaded archive is unexpectedly small. Check the download and retry."
            }

            New-Item -ItemType Directory -Force -Path $staging | Out-Null
            Write-Step "Extracting Elasticsearch..."
            Expand-Archive -LiteralPath $archive -DestinationPath $staging -Force
            $stagedHome = Join-Path $staging "elasticsearch-$Version"
            $stagedBatch = Join-Path $stagedHome "bin\elasticsearch.bat"
            if (-not (Test-Path -LiteralPath $stagedBatch -PathType Leaf)) {
                throw "The official archive did not contain bin\elasticsearch.bat."
            }

            $backup = $null
            if (Test-Path -LiteralPath $EsHome) {
                $backup = "$EsHome.backup-$((Get-Date).ToString('yyyyMMdd-HHmmss'))"
                Move-Item -LiteralPath $EsHome -Destination $backup
                Write-Step "Existing installation preserved at $backup"
            }
            try {
                Move-Item -LiteralPath $stagedHome -Destination $EsHome
            }
            catch {
                if ($backup -and (Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $EsHome)) {
                    Move-Item -LiteralPath $backup -Destination $EsHome
                    Write-Step "Restored the previous installation after the staged install failed."
                }
                throw
            }
            Write-Step "Elasticsearch $Version installed at $EsHome"
        }
        finally {
            if (Test-Path -LiteralPath $staging) {
                Remove-Item -LiteralPath $staging -Recurse -Force -ErrorAction SilentlyContinue
            }
            if (Test-Path -LiteralPath $archive) {
                Remove-Item -LiteralPath $archive -Force -ErrorAction SilentlyContinue
            }
        }
    }
    else {
        Write-Step "Elasticsearch $Version is already installed. Existing binaries were preserved."
    }

    if (-not (Test-Path -LiteralPath $ConfigPath -PathType Leaf)) {
        $dataYaml = $DataRoot.Replace("\", "/").Replace('"', '\"')
        $logsYaml = $LogsRoot.Replace("\", "/").Replace('"', '\"')
        $config = @"
cluster.name: crai-local
node.name: crai-local-node
discovery.type: single-node
network.host: 127.0.0.1
http.host: 127.0.0.1
http.port: 9200
transport.host: 127.0.0.1
path.data: "$dataYaml"
path.logs: "$logsYaml"
xpack.security.enabled: false
"@
        Set-Content -LiteralPath $ConfigPath -Value $config -Encoding UTF8
        Write-Step "Created loopback-only local development configuration."
    }
    else {
        Write-Step "Existing elasticsearch.yml was preserved: $ConfigPath"
    }

    Set-CraiJvmHeapOptions
    Set-CraiEnvironment
    Write-Step "Configured CRAI user environment variables."
    Write-Host ""
    Write-Host "Elasticsearch endpoint : $Endpoint"
    Write-Host "Data directory         : $DataRoot"
    Write-Host "Logs directory         : $LogsRoot"
    Write-Host "Config                 : $ConfigPath"
    Write-Host ""
    Write-Host "Next: open a NEW PowerShell window and run:"
    Write-Host "  .\scripts\Install-CraiElasticsearch.ps1 -Action Start"
    Write-Host "  Heap limit: $HeapSize (override with -HeapSize 4g or CRAI_ELASTICSEARCH_HEAP_SIZE)"
    Write-Host ""
    Write-Host "After Elasticsearch reports green/yellow health, restart CRAI Backend."
}

function Start-Elasticsearch {
    if (-not (Test-Path -LiteralPath $EsBatch -PathType Leaf)) {
        throw "Elasticsearch is not installed at $EsHome. Run this script with -Action Install first."
    }

    Set-CraiJvmHeapOptions
    $existing = Test-Elasticsearch
    if ($existing) {
        Write-Step ("Elasticsearch is already responding: version {0}, cluster {1}" -f $existing.version.number, $existing.cluster_name)
        return
    }

    $listener = Get-NetTCPConnection -LocalPort 9200 -State Listen -ErrorAction SilentlyContinue
    if ($listener) {
        throw "TCP port 9200 is already occupied, but it did not respond as Elasticsearch. Stop or reconfigure the conflicting process first."
    }

    Write-Step "Starting Elasticsearch in the foreground. Press Ctrl+C for a graceful shutdown."
    Write-Step "This local development instance listens only on 127.0.0.1."
    Push-Location $EsHome
    try {
        & $EsBatch
        if ($LASTEXITCODE -ne 0) {
            throw "Elasticsearch exited with code $LASTEXITCODE."
        }
    }
    finally {
        Pop-Location
    }
}

function Show-Status {
    $response = Test-Elasticsearch
    if (-not $response) {
        Write-Host "Elasticsearch is not responding at $Endpoint." -ForegroundColor Yellow
        Write-Host "Start it with: .\scripts\Install-CraiElasticsearch.ps1 -Action Start"
        return
    }

    $health = Invoke-RestMethod -Method Get -Uri "$Endpoint/_cluster/health" -TimeoutSec 5
    [pscustomobject]@{
        Name         = $response.name
        Cluster      = $response.cluster_name
        Version      = $response.version.number
        Endpoint     = $Endpoint
        Status       = $health.status
        Nodes        = $health.number_of_nodes
        ActiveShards = $health.active_shards
    } | Format-List
}

switch ($Action) {
    "Install" { Install-Elasticsearch }
    "Start"   { Start-Elasticsearch }
    "Status"  { Show-Status }
}
