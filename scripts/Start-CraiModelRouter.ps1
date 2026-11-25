[CmdletBinding()]
param(
    [string]$LlamaServerPath = "llama-server.exe",
    [string]$ModelsDirectory = $(if ($env:CRAI_MODELS_DIR) { $env:CRAI_MODELS_DIR } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models" } else { "D:\RYOMA-AI\Models" }),
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [ValidateRange(512, 131072)]
    [int]$ContextSize = 8192,
    [ValidateRange(0, 999)]
    [int]$GpuLayers = 99,
    [ValidateRange(1, 16)]
    [int]$MaxLoadedModels = 1,
    [ValidateRange(30, 600)]
    [int]$StartupTimeoutSeconds = 90
)

$ErrorActionPreference = "Stop"

$resolvedServer = (Get-Command $LlamaServerPath -ErrorAction Stop).Source
if (-not (Test-Path -LiteralPath $ModelsDirectory -PathType Container)) {
    throw "Models directory does not exist: $ModelsDirectory"
}
$resolvedModels = (Resolve-Path -LiteralPath $ModelsDirectory).Path

$helpText = (& $resolvedServer --help 2>&1 | Out-String)
$requiredOptions = @("--models-dir", "--models-max", "--no-models-autoload")
$missingOptions = @($requiredOptions | Where-Object { $helpText -notmatch [regex]::Escape($_) })
if ($missingOptions.Count -gt 0) {
    throw "This llama.cpp build does not expose router options: $($missingOptions -join ', '). Upgrade llama.cpp to a build with model-router support. No process was started."
}

$listener = Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
if ($listener) {
    throw "Port $Port is already listening. The existing process was not modified. Stop it deliberately or choose another port."
}

$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\runtime-router"
New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null
$stdout = Join-Path $runtimeRoot "router.stdout.log"
$stderr = Join-Path $runtimeRoot "router.stderr.log"
$pidPath = Join-Path $runtimeRoot "router.pid"

$arguments = @(
    "--host", "127.0.0.1",
    "--port", [string]$Port,
    "--models-dir", ('"' + $resolvedModels + '"'),
    "--models-max", [string]$MaxLoadedModels,
    "--no-models-autoload",
    "--ctx-size", [string]$ContextSize,
    "--n-gpu-layers", [string]$GpuLayers,
    "--parallel", "1"
)

$process = $null
try {
    $process = Start-Process -FilePath $resolvedServer -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    Set-Content -LiteralPath $pidPath -Value $process.Id -Encoding ascii

    $deadline = [DateTime]::UtcNow.AddSeconds($StartupTimeoutSeconds)
    $ready = $false
    $lastError = $null
    while ([DateTime]::UtcNow -lt $deadline) {
        $process.Refresh()
        if ($process.HasExited) {
            throw "llama.cpp router exited during startup (PID $($process.Id), exit code $($process.ExitCode)). See $stderr"
        }
        try {
            $health = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health" -TimeoutSec 3
            if ($health.status -eq "ok") {
                $ready = $true
                break
            }
        } catch {
            $lastError = $_.Exception.Message
        }
        Start-Sleep -Seconds 2
    }
    if (-not $ready) {
        throw "Router startup timed out. Last health probe: $lastError. See $stderr"
    }

    $models = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/models" -TimeoutSec 10
    $modelIds = @($models.data | ForEach-Object { [string]$_.id })
    if ($modelIds.Count -eq 0) {
        throw "The router started but discovered no GGUF models under $resolvedModels."
    }
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Discovered models:"
    $modelIds | ForEach-Object { Write-Host "  - $_" }
    Write-Host "Logs: $runtimeRoot"
    Write-Host "The router is configured with --no-models-autoload; CRAI must explicitly load a model before routing requests."
} catch {
    if ($process) {
        $process.Refresh()
        if (-not $process.HasExited) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
        }
    }
    Remove-Item -LiteralPath $pidPath -Force -ErrorAction SilentlyContinue
    throw
}
