[CmdletBinding()]
param(
    [string]$LlamaServerPath = "llama-server.exe",
    [string]$ModelsDirectory = $(if ($env:CRAI_MODELS_DIR) { $env:CRAI_MODELS_DIR } else { "C:\RYOMA-AI\Models" }),
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [string]$TextModelPath = $(if ($env:CRAI_TEXT_MODEL_PATH) { $env:CRAI_TEXT_MODEL_PATH } else { "C:\RYOMA-AI\Models\Qwen3.6-35B-A3B\Qwen3.6-35B-A3B-Q4_K_M-verified.gguf" }),
    [string]$VisionModelPath = $(if ($env:CRAI_VISION_MODEL_PATH) { $env:CRAI_VISION_MODEL_PATH } else { "C:\RYOMA-AI\Models\Gemma3-4B-Q4_K_M\gemma-3-4b-it-Q4_K_M.gguf" }),
    [ValidateRange(1024, 131072)]
    [int]$TextContextSize = 32768,
    [ValidateRange(1024, 32768)]
    [int]$VisionContextSize = 8192,
    [ValidateRange(0, 999)]
    [int]$GpuLayers = 99,
    [ValidateRange(1, 1)]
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
$resolvedTextModel = (Resolve-Path -LiteralPath $TextModelPath -ErrorAction Stop).Path
$resolvedVisionModel = (Resolve-Path -LiteralPath $VisionModelPath -ErrorAction Stop).Path
$modelsPrefix = $resolvedModels.TrimEnd('\') + '\'
if (-not $resolvedTextModel.StartsWith($modelsPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Text model must be located under ModelsDirectory: $resolvedTextModel"
}
if (-not $resolvedVisionModel.StartsWith($modelsPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Vision model must be located under ModelsDirectory: $resolvedVisionModel"
}
if ($resolvedTextModel -eq $resolvedVisionModel) {
    throw "Text and Vision model paths must be different."
}
function Get-GgufModelBytes([string]$ModelPath) {
    $modelFile = Get-Item -LiteralPath $ModelPath -ErrorAction Stop
    $files = @($modelFile)
    if ($modelFile.Name -match '^(?<prefix>.+)-00001-of-(?<count>\d+)\.gguf
$relativeTextModel = $resolvedTextModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeVisionModel = $resolvedVisionModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeTextModelForward = $relativeTextModel -replace '\\', '/'
$relativeVisionModelForward = $relativeVisionModel -replace '\\', '/'
$resolvedTextModelForward = $resolvedTextModel -replace '\\', '/'
$resolvedVisionModelForward = $resolvedVisionModel -replace '\\', '/'

$helpText = (& $resolvedServer --help 2>&1 | Out-String)
$requiredOptions = @("--models-dir", "--models-preset", "--models-max", "--no-models-autoload")
$missingOptions = @($requiredOptions | Where-Object { $helpText -notmatch [regex]::Escape($_) })
if ($missingOptions.Count -gt 0) {
    throw "This llama.cpp build does not expose router options: $($missingOptions -join ', '). Upgrade llama.cpp to a build with model-router support. No process was started."
}

$listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
if ($listener) {
    throw "Port $Port is already listening. The existing process was not modified. Stop it deliberately or choose another port."
}

$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\runtime-router"
New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null
$stdout = Join-Path $runtimeRoot "router.stdout.log"
$stderr = Join-Path $runtimeRoot "router.stderr.log"
$pidPath = Join-Path $runtimeRoot "router.pid"

$presetPath = Join-Path $runtimeRoot "models.ini"
$presetContent = @"
version = 1

[*]
ctx-size = 8192
n-gpu-layers = $GpuLayers
parallel = 1

[$resolvedTextModel]
ctx-size = $TextContextSize

[$resolvedVisionModel]
ctx-size = $VisionContextSize

[$resolvedTextModelForward]
ctx-size = $TextContextSize

[$resolvedVisionModelForward]
ctx-size = $VisionContextSize

[$([IO.Path]::GetFileName($resolvedTextModel))]
ctx-size = $TextContextSize

[$([IO.Path]::GetFileName($resolvedVisionModel))]
ctx-size = $VisionContextSize

[$relativeTextModel]
ctx-size = $TextContextSize

[$relativeVisionModel]
ctx-size = $VisionContextSize

[$relativeTextModelForward]
ctx-size = $TextContextSize

[$relativeVisionModelForward]
ctx-size = $VisionContextSize
"@
Set-Content -LiteralPath $presetPath -Value $presetContent -Encoding ascii

$arguments = @(
    "--host", "127.0.0.1",
    "--port", [string]$Port,
    "--models-dir", ('"' + $resolvedModels + '"'),
    "--models-preset", ('"' + $presetPath + '"'),
    "--models-max", [string]$MaxLoadedModels,
    "--no-models-autoload",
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
    $modelEntries = @($models.data)
    $modelIds = @($modelEntries | ForEach-Object { [string]$_.id })
    if ($modelIds.Count -eq 0) {
        throw "The router started but discovered no GGUF models under $resolvedModels."
    }
    $textEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedTextModel), [StringComparison]::OrdinalIgnoreCase) })
    $visionEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedVisionModel), [StringComparison]::OrdinalIgnoreCase) })
    if ($textEntry.Count -ne 1 -or $visionEntry.Count -ne 1) {
        throw "Could not uniquely match Text and Vision model IDs in /models. Inspect the discovered model list and configure paths explicitly."
    }
    $visionModalities = @($visionEntry[0].architecture.input_modalities)
    if ($visionModalities -notcontains "image") {
        throw "Gemma model was discovered but does not advertise image input. Verify the matching mmproj-model-f16.gguf is present beside the text GGUF."
    }
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry[0].id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", [string]$visionEntry[0].id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", [string]$visionModelWeightsMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", [string]$visionModelWeightsMiB, "Process")
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Text model ID: $($textEntry[0].id)"
    Write-Host "Vision model ID: $($visionEntry[0].id)"
    Write-Host "Text model weights (GGUF): $textModelWeightsMiB MiB"
    Write-Host "Vision model weights (GGUF + mmproj): $visionModelWeightsMiB MiB"
    Write-Host "Text context: $TextContextSize · Vision context: $VisionContextSize"
    Write-Host "CRAI_TEXT_MODEL_ID and CRAI_VISION_MODEL_ID were saved to the current Windows user environment. Restart CRAI Backend to apply them."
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
) {
        $prefix = $Matches['prefix']
        $count = [int]$Matches['count']
        $shardPattern = '^' + [regex]::Escape($prefix) + '-\d{5}-of-' + ('{0:D5}' -f $count) + '\.gguf
$relativeTextModel = $resolvedTextModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeVisionModel = $resolvedVisionModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeTextModelForward = $relativeTextModel -replace '\\', '/'
$relativeVisionModelForward = $relativeVisionModel -replace '\\', '/'
$resolvedTextModelForward = $resolvedTextModel -replace '\\', '/'
$resolvedVisionModelForward = $resolvedVisionModel -replace '\\', '/'

$helpText = (& $resolvedServer --help 2>&1 | Out-String)
$requiredOptions = @("--models-dir", "--models-preset", "--models-max", "--no-models-autoload")
$missingOptions = @($requiredOptions | Where-Object { $helpText -notmatch [regex]::Escape($_) })
if ($missingOptions.Count -gt 0) {
    throw "This llama.cpp build does not expose router options: $($missingOptions -join ', '). Upgrade llama.cpp to a build with model-router support. No process was started."
}

$listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
if ($listener) {
    throw "Port $Port is already listening. The existing process was not modified. Stop it deliberately or choose another port."
}

$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\runtime-router"
New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null
$stdout = Join-Path $runtimeRoot "router.stdout.log"
$stderr = Join-Path $runtimeRoot "router.stderr.log"
$pidPath = Join-Path $runtimeRoot "router.pid"

$presetPath = Join-Path $runtimeRoot "models.ini"
$presetContent = @"
version = 1

[*]
ctx-size = 8192
n-gpu-layers = $GpuLayers
parallel = 1

[$resolvedTextModel]
ctx-size = $TextContextSize

[$resolvedVisionModel]
ctx-size = $VisionContextSize

[$resolvedTextModelForward]
ctx-size = $TextContextSize

[$resolvedVisionModelForward]
ctx-size = $VisionContextSize

[$([IO.Path]::GetFileName($resolvedTextModel))]
ctx-size = $TextContextSize

[$([IO.Path]::GetFileName($resolvedVisionModel))]
ctx-size = $VisionContextSize

[$relativeTextModel]
ctx-size = $TextContextSize

[$relativeVisionModel]
ctx-size = $VisionContextSize

[$relativeTextModelForward]
ctx-size = $TextContextSize

[$relativeVisionModelForward]
ctx-size = $VisionContextSize
"@
Set-Content -LiteralPath $presetPath -Value $presetContent -Encoding ascii

$arguments = @(
    "--host", "127.0.0.1",
    "--port", [string]$Port,
    "--models-dir", ('"' + $resolvedModels + '"'),
    "--models-preset", ('"' + $presetPath + '"'),
    "--models-max", [string]$MaxLoadedModels,
    "--no-models-autoload",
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
    $modelEntries = @($models.data)
    $modelIds = @($modelEntries | ForEach-Object { [string]$_.id })
    if ($modelIds.Count -eq 0) {
        throw "The router started but discovered no GGUF models under $resolvedModels."
    }
    $textEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedTextModel), [StringComparison]::OrdinalIgnoreCase) })
    $visionEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedVisionModel), [StringComparison]::OrdinalIgnoreCase) })
    if ($textEntry.Count -ne 1 -or $visionEntry.Count -ne 1) {
        throw "Could not uniquely match Text and Vision model IDs in /models. Inspect the discovered model list and configure paths explicitly."
    }
    $visionModalities = @($visionEntry[0].architecture.input_modalities)
    if ($visionModalities -notcontains "image") {
        throw "Gemma model was discovered but does not advertise image input. Verify the matching mmproj-model-f16.gguf is present beside the text GGUF."
    }
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry[0].id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", [string]$visionEntry[0].id, "User")
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Text model ID: $($textEntry[0].id)"
    Write-Host "Vision model ID: $($visionEntry[0].id)"
    Write-Host "Text context: $TextContextSize · Vision context: $VisionContextSize"
    Write-Host "CRAI_TEXT_MODEL_ID and CRAI_VISION_MODEL_ID were saved to the current Windows user environment. Restart CRAI Backend to apply them."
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

        $files = @(Get-ChildItem -LiteralPath $modelFile.DirectoryName -File | Where-Object { $_.Name -match $shardPattern })
        if ($files.Count -ne $count) {
            throw "GGUF model shard set is incomplete for $ModelPath (expected $count, found $($files.Count))."
        }
    }
    $total = [uint64]0
    foreach ($item in $files) {
        $total += [uint64]$item.Length
    }
    return $total
}

$textModelBytes = Get-GgufModelBytes $resolvedTextModel
$visionModelBytes = Get-GgufModelBytes $resolvedVisionModel
$visionProjectors = @(Get-ChildItem -LiteralPath (Split-Path -Parent $resolvedVisionModel) -File -Filter 'mmproj*.gguf')
if ($visionProjectors.Count -ne 1) {
    throw "Expected exactly one matching mmproj*.gguf beside the Vision model; found $($visionProjectors.Count). Resolve the projector before starting the router."
}
$visionModelBytes += [uint64]$visionProjectors[0].Length
$textModelWeightsMiB = [uint64][Math]::Ceiling($textModelBytes / 1MB)
$visionModelWeightsMiB = [uint64][Math]::Ceiling($visionModelBytes / 1MB)
$relativeTextModel = $resolvedTextModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeVisionModel = $resolvedVisionModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeTextModelForward = $relativeTextModel -replace '\\', '/'
$relativeVisionModelForward = $relativeVisionModel -replace '\\', '/'
$resolvedTextModelForward = $resolvedTextModel -replace '\\', '/'
$resolvedVisionModelForward = $resolvedVisionModel -replace '\\', '/'

$helpText = (& $resolvedServer --help 2>&1 | Out-String)
$requiredOptions = @("--models-dir", "--models-preset", "--models-max", "--no-models-autoload")
$missingOptions = @($requiredOptions | Where-Object { $helpText -notmatch [regex]::Escape($_) })
if ($missingOptions.Count -gt 0) {
    throw "This llama.cpp build does not expose router options: $($missingOptions -join ', '). Upgrade llama.cpp to a build with model-router support. No process was started."
}

$listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
if ($listener) {
    throw "Port $Port is already listening. The existing process was not modified. Stop it deliberately or choose another port."
}

$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\runtime-router"
New-Item -ItemType Directory -Force -Path $runtimeRoot | Out-Null
$stdout = Join-Path $runtimeRoot "router.stdout.log"
$stderr = Join-Path $runtimeRoot "router.stderr.log"
$pidPath = Join-Path $runtimeRoot "router.pid"

$presetPath = Join-Path $runtimeRoot "models.ini"
$presetContent = @"
version = 1

[*]
ctx-size = 8192
n-gpu-layers = $GpuLayers
parallel = 1

[$resolvedTextModel]
ctx-size = $TextContextSize

[$resolvedVisionModel]
ctx-size = $VisionContextSize

[$resolvedTextModelForward]
ctx-size = $TextContextSize

[$resolvedVisionModelForward]
ctx-size = $VisionContextSize

[$([IO.Path]::GetFileName($resolvedTextModel))]
ctx-size = $TextContextSize

[$([IO.Path]::GetFileName($resolvedVisionModel))]
ctx-size = $VisionContextSize

[$relativeTextModel]
ctx-size = $TextContextSize

[$relativeVisionModel]
ctx-size = $VisionContextSize

[$relativeTextModelForward]
ctx-size = $TextContextSize

[$relativeVisionModelForward]
ctx-size = $VisionContextSize
"@
Set-Content -LiteralPath $presetPath -Value $presetContent -Encoding ascii

$arguments = @(
    "--host", "127.0.0.1",
    "--port", [string]$Port,
    "--models-dir", ('"' + $resolvedModels + '"'),
    "--models-preset", ('"' + $presetPath + '"'),
    "--models-max", [string]$MaxLoadedModels,
    "--no-models-autoload",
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
    $modelEntries = @($models.data)
    $modelIds = @($modelEntries | ForEach-Object { [string]$_.id })
    if ($modelIds.Count -eq 0) {
        throw "The router started but discovered no GGUF models under $resolvedModels."
    }
    $textEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedTextModel), [StringComparison]::OrdinalIgnoreCase) })
    $visionEntry = @($modelEntries | Where-Object { ([string]$_.id).EndsWith([IO.Path]::GetFileName($resolvedVisionModel), [StringComparison]::OrdinalIgnoreCase) })
    if ($textEntry.Count -ne 1 -or $visionEntry.Count -ne 1) {
        throw "Could not uniquely match Text and Vision model IDs in /models. Inspect the discovered model list and configure paths explicitly."
    }
    $visionModalities = @($visionEntry[0].architecture.input_modalities)
    if ($visionModalities -notcontains "image") {
        throw "Gemma model was discovered but does not advertise image input. Verify the matching mmproj-model-f16.gguf is present beside the text GGUF."
    }
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry[0].id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", [string]$visionEntry[0].id, "User")
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Text model ID: $($textEntry[0].id)"
    Write-Host "Vision model ID: $($visionEntry[0].id)"
    Write-Host "Text context: $TextContextSize · Vision context: $VisionContextSize"
    Write-Host "CRAI_TEXT_MODEL_ID and CRAI_VISION_MODEL_ID were saved to the current Windows user environment. Restart CRAI Backend to apply them."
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
