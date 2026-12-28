[CmdletBinding()]
param(
    [string]$PrimaryModelPath = $env:CRAI_MODEL,

    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$ReviewerModelPath,

    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$TesterModelPath,

    [string]$LlamaServerPath = "llama-server.exe",
    [ValidateRange(1024, 65535)]
    [int]$ReviewerPort = 8083,
    [ValidateRange(1024, 65535)]
    [int]$TesterPort = 8084,
    [ValidateRange(512, 131072)]
    [int]$ContextSize = 4096,
    [ValidateRange(0, 999)]
    [int]$GpuLayers = 0,
    [ValidateRange(30, 600)]
    [int]$StartupTimeoutSeconds = 180,
    [switch]$PersistUserEnvironment,
    [switch]$PersistMachineEnvironment
)

$ErrorActionPreference = "Stop"
if ($PersistMachineEnvironment) {
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "PersistMachineEnvironment requires an elevated PowerShell session. No runtimes were started."
    }
}

function Resolve-ModelFile([string]$Path) {
    return (Resolve-Path -LiteralPath $Path).Path
}

function Wait-AgentRuntime([string]$BaseUrl, [string]$ExpectedModel, [System.Diagnostics.Process]$Process) {
    $deadline = [DateTime]::UtcNow.AddSeconds($StartupTimeoutSeconds)
    $lastError = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        $Process.Refresh()
        if ($Process.HasExited) {
            throw "llama-server exited before becoming ready (PID $($Process.Id), exit code $($Process.ExitCode))."
        }
        try {
            $health = Invoke-RestMethod -Uri "$BaseUrl/health" -TimeoutSec 3
            if ($health.status -eq "ok") {
                $models = Invoke-RestMethod -Uri "$BaseUrl/v1/models" -TimeoutSec 5
                $ids = @($models.data | ForEach-Object { [string]$_.id })
                if ($ids -contains $ExpectedModel) { return $ids }
                throw "Runtime is healthy but /v1/models did not report expected alias '$ExpectedModel'. Reported: $($ids -join ', ')"
            }
        } catch {
            $lastError = $_.Exception.Message
        }
        Start-Sleep -Seconds 2
    }
    throw "Runtime startup timed out at $BaseUrl. Last probe: $lastError"
}

if ([string]::IsNullOrWhiteSpace($PrimaryModelPath)) {
    throw "Set CRAI_MODEL or pass -PrimaryModelPath so the launcher can verify both agent models differ from the primary model."
}
$PrimaryModelPath = Resolve-ModelFile $PrimaryModelPath
$ReviewerModelPath = Resolve-ModelFile $ReviewerModelPath
$TesterModelPath = Resolve-ModelFile $TesterModelPath
$LlamaServer = (Get-Command $LlamaServerPath -ErrorAction Stop).Source

if ($ReviewerPort -eq $TesterPort) { throw "ReviewerPort and TesterPort must be different." }
$primaryHash = (Get-FileHash -LiteralPath $PrimaryModelPath -Algorithm SHA256).Hash
$reviewerHash = (Get-FileHash -LiteralPath $ReviewerModelPath -Algorithm SHA256).Hash
$testerHash = (Get-FileHash -LiteralPath $TesterModelPath -Algorithm SHA256).Hash
if ($reviewerHash -eq $testerHash) {
    throw "Reviewer and Tester model files have identical SHA-256 hashes."
}
if ($reviewerHash -eq $primaryHash -or $testerHash -eq $primaryHash) {
    throw "Reviewer and Tester weights must both differ from the primary CRAI model."
}

$reviewerAlias = "crai-reviewer-independent"
$testerAlias = "crai-tester-independent"
$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\agent-runtimes"
New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null

$specs = @(
    [pscustomobject]@{ Role = "Reviewer"; Model = $ReviewerModelPath; Alias = $reviewerAlias; Port = $ReviewerPort },
    [pscustomobject]@{ Role = "Tester"; Model = $TesterModelPath; Alias = $testerAlias; Port = $TesterPort }
)
foreach ($spec in $specs) {
    $listener = Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort $spec.Port -State Listen -ErrorAction SilentlyContinue
    if ($listener) { throw "Port $($spec.Port) is already listening. Stop the existing process or choose another port." }
}

$started = [System.Collections.Generic.List[object]]::new()
try {
    foreach ($spec in $specs) {
        $stdout = Join-Path $runtimeRoot "$($spec.Role.ToLowerInvariant()).stdout.log"
        $stderr = Join-Path $runtimeRoot "$($spec.Role.ToLowerInvariant()).stderr.log"
        $arguments = @(
            "--model", ('"' + $spec.Model + '"'),
            "--host", "127.0.0.1",
            "--port", [string]$spec.Port,
            "--alias", $spec.Alias,
            "--ctx-size", [string]$ContextSize,
            "--n-gpu-layers", [string]$GpuLayers,
            "--parallel", "1"
        )
        $startParams = @{
            FilePath = $LlamaServer
            ArgumentList = $arguments
            PassThru = $true
            WindowStyle = "Hidden"
            RedirectStandardOutput = $stdout
            RedirectStandardError = $stderr
        }
        $process = Start-Process @startParams
        $started.Add([pscustomobject]@{
            Role = $spec.Role; Port = $spec.Port; Alias = $spec.Alias
            Model = $spec.Model; ProcessId = $process.Id; Process = $process
        })
    }

    $reviewer = $started | Where-Object Role -eq "Reviewer"
    $tester = $started | Where-Object Role -eq "Tester"
    $null = Wait-AgentRuntime "http://127.0.0.1:$ReviewerPort" $reviewerAlias $reviewer.Process
    $null = Wait-AgentRuntime "http://127.0.0.1:$TesterPort" $testerAlias $tester.Process

    $env:CRAI_AGENT_REVIEWER_URL = "http://127.0.0.1:$ReviewerPort"
    $env:CRAI_AGENT_REVIEWER_MODEL = $reviewerAlias
    $env:CRAI_AGENT_TESTER_URL = "http://127.0.0.1:$TesterPort"
    $env:CRAI_AGENT_TESTER_MODEL = $testerAlias
    $env:CRAI_AGENT_CITATION_REVIEWER_URL = "http://127.0.0.1:$ReviewerPort"
    $env:CRAI_AGENT_CITATION_REVIEWER_MODEL = $reviewerAlias
    $env:CRAI_MODEL_SHA256 = $primaryHash
    $env:CRAI_AGENT_ARCHITECT_MODEL_SHA256 = $primaryHash
    $env:CRAI_AGENT_REVIEWER_MODEL_SHA256 = $reviewerHash
    $env:CRAI_AGENT_TESTER_MODEL_SHA256 = $testerHash
    $env:CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256 = $reviewerHash

    if ($PersistUserEnvironment) {
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_REVIEWER_URL", $env:CRAI_AGENT_REVIEWER_URL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_REVIEWER_MODEL", $env:CRAI_AGENT_REVIEWER_MODEL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_TESTER_URL", $env:CRAI_AGENT_TESTER_URL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_TESTER_MODEL", $env:CRAI_AGENT_TESTER_MODEL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_CITATION_REVIEWER_URL", $env:CRAI_AGENT_CITATION_REVIEWER_URL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_CITATION_REVIEWER_MODEL", $env:CRAI_AGENT_CITATION_REVIEWER_MODEL, "User")
        [Environment]::SetEnvironmentVariable("CRAI_MODEL_SHA256", $env:CRAI_MODEL_SHA256, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_ARCHITECT_MODEL_SHA256", $env:CRAI_AGENT_ARCHITECT_MODEL_SHA256, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_REVIEWER_MODEL_SHA256", $env:CRAI_AGENT_REVIEWER_MODEL_SHA256, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_TESTER_MODEL_SHA256", $env:CRAI_AGENT_TESTER_MODEL_SHA256, "User")
        [Environment]::SetEnvironmentVariable("CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256", $env:CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256, "User")
    }

    if ($PersistMachineEnvironment) {
        foreach ($name in @(
            "CRAI_AGENT_REVIEWER_URL","CRAI_AGENT_REVIEWER_MODEL",
            "CRAI_AGENT_TESTER_URL","CRAI_AGENT_TESTER_MODEL",
            "CRAI_AGENT_CITATION_REVIEWER_URL","CRAI_AGENT_CITATION_REVIEWER_MODEL",
            "CRAI_MODEL_SHA256","CRAI_AGENT_ARCHITECT_MODEL_SHA256",
            "CRAI_AGENT_REVIEWER_MODEL_SHA256","CRAI_AGENT_TESTER_MODEL_SHA256",
            "CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256"
        )) {
            [Environment]::SetEnvironmentVariable($name, [Environment]::GetEnvironmentVariable($name,"Process"), "Machine")
        }
    }

    $manifest = [pscustomobject]@{
        StartedAt = [DateTime]::UtcNow.ToString("o")
        LlamaServer = $LlamaServer
        ContextSize = $ContextSize
        GpuLayers = $GpuLayers
        PrimaryModel = $PrimaryModelPath
        ModelSha256 = [ordered]@{
            Primary = $primaryHash.ToLowerInvariant()
            Reviewer = $reviewerHash.ToLowerInvariant()
            Tester = $testerHash.ToLowerInvariant()
        }
        Runtimes = @($started | ForEach-Object {
            [pscustomobject]@{
                Role = $_.Role
                Url = "http://127.0.0.1:$($_.Port)"
                Port = $_.Port
                Model = $_.Alias
                ModelPath = $_.Model
                ProcessId = $_.ProcessId
            }
        })
    }
    $manifestPath = Join-Path $runtimeRoot "runtimes.json"
    $manifest | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $manifestPath -Encoding UTF8

    Write-Host "Independent CRAI agent runtimes are ready." -ForegroundColor Green
    $manifest.Runtimes | Format-Table Role, Url, Model, ProcessId -AutoSize
    Write-Host "Runtime manifest: $manifestPath"
    Write-Host "Restart the CRAI backend so it inherits the configured environment variables."
    if (-not $PersistUserEnvironment -and -not $PersistMachineEnvironment) {
        Write-Host "Environment variables are set only in this PowerShell process. Start CRAI backend from this session."
    }
    if ($PersistMachineEnvironment) {
        Write-Host "Machine environment variables were persisted. Restart the CRAI-Backend service so it inherits them."
    }
}
catch {
    foreach ($entry in $started) {
        try {
            $entry.Process.Refresh()
            if (-not $entry.Process.HasExited) {
                Stop-Process -Id $entry.ProcessId -Force -ErrorAction SilentlyContinue
            }
        } catch {}
    }
    throw
}
