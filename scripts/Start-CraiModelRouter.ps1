[CmdletBinding()]
param(
    [string]$LlamaServerPath = $(if ($env:CRAI_LLAMA_SERVER_PATH) { $env:CRAI_LLAMA_SERVER_PATH } else { "llama-server.exe" }),
    [string]$ModelsDirectory = $(if ($env:CRAI_MODELS_DIR) { $env:CRAI_MODELS_DIR } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models" } else { "D:\RYOMA-AI\Models" }),
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [string]$TextModelPath = $(if ($env:CRAI_TEXT_MODEL_PATH) { $env:CRAI_TEXT_MODEL_PATH } elseif ($env:CRAI_MODELS_DIR) { Join-Path $env:CRAI_MODELS_DIR "Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" } else { "D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" }),
    [string]$VisionModelPath = $(if ($env:CRAI_VISION_MODEL_PATH) { $env:CRAI_VISION_MODEL_PATH } elseif ($env:CRAI_MODELS_DIR) { Join-Path $env:CRAI_MODELS_DIR "Gemma3-4B-Q4_K_M\gemma-3-4b-it-Q4_K_M.gguf" } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models\Gemma3-4B-Q4_K_M\gemma-3-4b-it-Q4_K_M.gguf" } else { "D:\RYOMA-AI\Models\Gemma3-4B-Q4_K_M\gemma-3-4b-it-Q4_K_M.gguf" }),
    [ValidateRange(1024, 131072)]
    [int]$TextContextSize = 32768,
    [ValidateRange(1024, 32768)]
    [int]$VisionContextSize = 8192,
    [ValidateRange(0, 999)]
    [int]$GpuLayers = 99,
    [bool]$AutoFit = $true,
    [ValidateRange(256, 16384)]
    [int]$FitTargetMiB = 1024,
    [switch]$EnableCpuMoe,
    [ValidateRange(0, 131072)]
    [int]$MoeCacheMiB = 0,
    [ValidateRange(0.0, 1.0)]
    [double]$MoeCacheCpuShare = 0.0,
    [ValidateRange(1, 1)]
    [int]$MaxLoadedModels = 1,
    [ValidateRange(1, 16)]
    [int]$MaxParallel = 1,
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
$modelsPrefix = $resolvedModels.TrimEnd('\') + '\'
if (-not $resolvedTextModel.StartsWith($modelsPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Text model must be located under ModelsDirectory: $resolvedTextModel"
}

# Vision is optional. Explicitly configured paths must exist; the historical
# default Gemma path is auto-detected only when the file is present.
$visionPathExplicit = $PSBoundParameters.ContainsKey("VisionModelPath") -or
    -not [string]::IsNullOrWhiteSpace($env:CRAI_VISION_MODEL_PATH)
$resolvedVisionModel = $null
$visionModelBytes = [uint64]0
if (-not [string]::IsNullOrWhiteSpace($VisionModelPath) -and
    (Test-Path -LiteralPath $VisionModelPath -PathType Leaf)) {
    $resolvedVisionModel = (Resolve-Path -LiteralPath $VisionModelPath -ErrorAction Stop).Path
    if (-not $resolvedVisionModel.StartsWith($modelsPrefix, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Vision model must be located under ModelsDirectory: $resolvedVisionModel"
    }
    if ($resolvedTextModel -eq $resolvedVisionModel) {
        throw "Text and Vision model paths must be different."
    }
}
elseif ($visionPathExplicit) {
    throw "The explicitly configured Vision model does not exist: $VisionModelPath"
}
else {
    Write-Warning "No Vision model is installed/configured. Starting the Text-only Router; image and Asset Vision features remain unavailable."
}
function Get-GgufModelBytes([string]$ModelPath) {
    $modelFile = Get-Item -LiteralPath $ModelPath -ErrorAction Stop
    $files = @($modelFile)
    if ($modelFile.Name -match '^(?<prefix>.+)-00001-of-(?<count>\d+)\.gguf$') {
        $prefix = $Matches['prefix']
        $count = [int]$Matches['count']
        $shardPattern = '^' + [regex]::Escape($prefix) + '-\d{5}-of-' + ('{0:D5}' -f $count) + '\.gguf$'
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
if ($resolvedVisionModel) {
    $visionModelBytes = Get-GgufModelBytes $resolvedVisionModel
    $visionProjectors = @(Get-ChildItem -LiteralPath (Split-Path -Parent $resolvedVisionModel) -File -Filter 'mmproj*.gguf')
    if ($visionProjectors.Count -ne 1) {
        throw "Expected exactly one matching mmproj*.gguf beside the Vision model; found $($visionProjectors.Count). Resolve the projector before starting the router."
    }
    $visionModelBytes += [uint64]$visionProjectors[0].Length
}
$textModelWeightsMiB = [uint64][Math]::Ceiling($textModelBytes / 1MB)
$visionModelWeightsMiB = if ($resolvedVisionModel) { [uint64][Math]::Ceiling($visionModelBytes / 1MB) } else { [uint64]0 }
$relativeTextModel = $resolvedTextModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
$relativeTextModelForward = $relativeTextModel -replace '\\', '/'
$resolvedTextModelForward = $resolvedTextModel -replace '\\', '/'
if ($resolvedVisionModel) {
    $relativeVisionModel = $resolvedVisionModel.Substring($resolvedModels.TrimEnd('\').Length).TrimStart('\')
    $relativeVisionModelForward = $relativeVisionModel -replace '\\', '/'
    $resolvedVisionModelForward = $resolvedVisionModel -replace '\\', '/'
}

$helpText = (& $resolvedServer --help 2>&1 | Out-String)
$requiredOptions = @("--models-dir", "--models-preset", "--models-max", "--no-models-autoload")
$missingOptions = @($requiredOptions | Where-Object { $helpText -notmatch [regex]::Escape($_) })
if ($missingOptions.Count -gt 0) {
    throw "This llama.cpp build does not expose router options: $($missingOptions -join ', '). Upgrade llama.cpp to a build with model-router support. No process was started."
}

$supportsAutoFit = ($helpText -match '(?m)--fit(?:\s|$)') -and ($helpText -match '(?m)--fit-target(?:\s|$)')
if ($AutoFit -and $supportsAutoFit) {
    # Keep the explicitly configured context sizes, but let llama.cpp choose
    # the GPU layer count that fits the currently visible device memory.
    $gpuPlacementPreset = "fit = on`nfit-target = $FitTargetMiB"
} else {
    $gpuPlacementPreset = "n-gpu-layers = $GpuLayers"
    if ($AutoFit) {
        Write-Warning "This llama.cpp build does not expose --fit and --fit-target; falling back to the explicit -GpuLayers value ($GpuLayers)."
    }
}

$textMoePreset = ""
if ($EnableCpuMoe) {
    if ($helpText -notmatch [regex]::Escape("--cpu-moe")) {
        throw "-EnableCpuMoe was requested, but this llama.cpp build does not expose --cpu-moe."
    }
    $textMoePreset = "cpu-moe = true"
    if ($MoeCacheMiB -gt 0) {
        if ($helpText -notmatch [regex]::Escape("--moe-cache-mib")) {
            throw "-MoeCacheMiB was set, but this llama.cpp build does not expose --moe-cache-mib."
        }
        $textMoePreset += "`nmoe-cache-mib = $MoeCacheMiB"
    }
    if ($MoeCacheCpuShare -gt 0) {
        if ($MoeCacheMiB -le 0) {
            throw "-MoeCacheCpuShare requires -MoeCacheMiB greater than zero."
        }
        if ($helpText -notmatch [regex]::Escape("--moe-cache-cpu-share")) {
            throw "-MoeCacheCpuShare was set, but this llama.cpp build does not expose --moe-cache-cpu-share."
        }
        $textMoePreset += "`nmoe-cache-cpu-share = $MoeCacheCpuShare"
    }
} elseif ($MoeCacheMiB -gt 0 -or $MoeCacheCpuShare -gt 0) {
    throw "-MoeCacheMiB and -MoeCacheCpuShare require -EnableCpuMoe."
}

$storagePresetLines = @()
$supportsLoadMode = $helpText -match [regex]::Escape("--load-mode")
$supportsLazyMode = $helpText -match [regex]::Escape("--lazy-mode")
if ($supportsLoadMode) {
    $storagePresetLines += "load-mode = mmap"
    if ($supportsLazyMode) {
        $storagePresetLines += "lazy-mode = auto"
    }
} elseif ($supportsLazyMode) {
    Write-Warning "--lazy-mode is available but --load-mode is not; lazy loading was not enabled because it requires mmap."
}
$storagePreset = $storagePresetLines -join "`n"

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
$presetLines = @(
    "version = 1",
    "",
    "[*]",
    "ctx-size = 8192",
    $gpuPlacementPreset,
    $storagePreset,
    "parallel = $MaxParallel",
    "",
    "[$resolvedTextModel]",
    "ctx-size = $TextContextSize",
    $textMoePreset,
    "",
    "[$resolvedTextModelForward]",
    "ctx-size = $TextContextSize",
    $textMoePreset,
    "",
    "[$([IO.Path]::GetFileName($resolvedTextModel))]",
    "ctx-size = $TextContextSize",
    $textMoePreset,
    "",
    "[$relativeTextModel]",
    "ctx-size = $TextContextSize",
    $textMoePreset,
    "",
    "[$relativeTextModelForward]",
    "ctx-size = $TextContextSize",
    $textMoePreset
)
if ($resolvedVisionModel) {
    $presetLines += @(
        "",
        "[$resolvedVisionModel]",
        "ctx-size = $VisionContextSize",
        "",
        "[$resolvedVisionModelForward]",
        "ctx-size = $VisionContextSize",
        "",
        "[$([IO.Path]::GetFileName($resolvedVisionModel))]",
        "ctx-size = $VisionContextSize",
        "",
        "[$relativeVisionModel]",
        "ctx-size = $VisionContextSize",
        "",
        "[$relativeVisionModelForward]",
        "ctx-size = $VisionContextSize"
    )
}
$presetContent = $presetLines -join "`n"
Set-Content -LiteralPath $presetPath -Value $presetContent -Encoding ascii

$arguments = @(
    "--host", "127.0.0.1",
    "--port", [string]$Port,
    "--models-dir", ('"' + $resolvedModels + '"'),
    "--models-preset", ('"' + $presetPath + '"'),
    "--models-max", [string]$MaxLoadedModels,
    "--no-models-autoload",
    "--parallel", [string]$MaxParallel
)

$process = $null
try {
    $process = Start-Process -FilePath $resolvedServer -ArgumentList $arguments -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    Set-Content -LiteralPath $pidPath -Value $process.Id -Encoding ascii
    $metadataPath = Join-Path $runtimeRoot "router.json"
    $routerMetadata = [ordered]@{
        process_id = $process.Id
        executable_path = $resolvedServer
        port = $Port
        models_directory = $resolvedModels
        preset_path = $presetPath
        started_at_utc = $process.StartTime.ToUniversalTime().ToString("o")
    }
    $metadataTemporaryPath = "$metadataPath.$([guid]::NewGuid().ToString('N')).tmp"
    $routerMetadata | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $metadataTemporaryPath -Encoding UTF8
    Move-Item -LiteralPath $metadataTemporaryPath -Destination $metadataPath -Force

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
    if ($modelEntries.Count -eq 0) {
        throw "The router started but discovered no GGUF models under $resolvedModels."
    }
    function Normalize-ModelPath([string]$Value) {
        if ([string]::IsNullOrWhiteSpace($Value)) { return "" }
        return $Value.Trim().Trim('"').Replace('/', '\').TrimEnd('\')
    }
    function ConvertTo-RouterModelEntry([object]$Entry) {
        # llama.cpp builds have returned both OpenAI-style objects and plain
        # string IDs from /models. Preserve the actual ID in either format.
        if ($Entry -is [string]) {
            return [pscustomobject]@{
                id = $Entry
                path = ""
                name = ""
                architecture = $null
            }
        }
        $idProperty = $Entry.PSObject.Properties['id']
        $pathProperty = $Entry.PSObject.Properties['path']
        $nameProperty = $Entry.PSObject.Properties['name']
        $architectureProperty = $Entry.PSObject.Properties['architecture']
        $id = ""
        $path = ""
        $name = ""
        $architecture = $null
        if ($idProperty) { $id = [string]$idProperty.Value }
        if ($pathProperty) { $path = [string]$pathProperty.Value }
        if ($nameProperty) { $name = [string]$nameProperty.Value }
        if ($architectureProperty) { $architecture = $architectureProperty.Value }
        return [pscustomobject]@{
            id = $id
            path = $path
            name = $name
            architecture = $architecture
        }
    }
    $routerEntries = @($modelEntries | ForEach-Object { ConvertTo-RouterModelEntry $_ })
    $modelIds = @($routerEntries | ForEach-Object { $_.id } | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    function Find-RouterModelEntry([object[]]$Entries, [string]$ModelPath, [string]$ModelsRoot, [string]$Role) {
        $fileName = [IO.Path]::GetFileName($ModelPath)
        $directoryName = [IO.Path]::GetFileName((Split-Path -Parent $ModelPath))
        $normalizedTarget = Normalize-ModelPath $ModelPath
        $relativeTarget = Normalize-ModelPath $ModelPath.Substring($ModelsRoot.TrimEnd('\').Length).TrimStart('\')
        $ranked = @(
            foreach ($entry in $Entries) {
                $normalizedId = Normalize-ModelPath ([string]$entry.id)
                $normalizedPath = Normalize-ModelPath ([string]$entry.path)
                $normalizedName = Normalize-ModelPath ([string]$entry.name)
                $score = 0

                # Prefer a full relative path. A directory or filename-only ID
                # is weaker because it can refer to another GGUF in the tree.
                if ($normalizedId -and [string]::Equals($normalizedId, $relativeTarget, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 400
                }
                elseif ($normalizedId -and [string]::Equals($normalizedId, $normalizedTarget, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 400
                }
                elseif ($normalizedPath -and (
                    [string]::Equals($normalizedPath, $normalizedTarget, [StringComparison]::OrdinalIgnoreCase) -or
                    [string]::Equals($normalizedPath, $relativeTarget, [StringComparison]::OrdinalIgnoreCase)
                )) {
                    $score = 400
                }
                elseif ($normalizedName -and [string]::Equals($normalizedName, $fileName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 300
                }
                elseif ($normalizedId -and [string]::Equals($normalizedId, $fileName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 300
                }
                elseif ($normalizedName -and [string]::Equals($normalizedName, $directoryName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 200
                }
                elseif ($normalizedId -and [string]::Equals($normalizedId, $directoryName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 200
                }

                if ($score -gt 0) {
                    [pscustomobject]@{ entry = $entry; score = $score; normalized_id = $normalizedId }
                }
            }
        )
        if ($ranked.Count -eq 0) {
            $best = @()
        }
        else {
            $bestScore = ($ranked | Measure-Object -Property score -Maximum).Maximum
            $best = @($ranked | Where-Object { $_.score -eq $bestScore })
        }

        # IDs that differ only by slash direction are the same relative model
        # path. Collapse those aliases, preferring llama.cpp's forward-slash ID.
        $unique = @{}
        foreach ($candidate in $best) {
            $key = $candidate.normalized_id.ToLowerInvariant()
            if (-not $key) { $key = ([string]$candidate.entry.path).ToLowerInvariant() }
            if (-not $unique.ContainsKey($key)) {
                $unique[$key] = $candidate
            }
            elseif ($candidate.entry.id.Contains('/') -and -not $unique[$key].entry.id.Contains('/')) {
                $unique[$key] = $candidate
            }
        }

        if ($unique.Count -ne 1) {
            $discovered = @($Entries | ForEach-Object {
                "id='$([string]$_.id)' path='$([string]$_.path)' name='$([string]$_.name)'"
            }) -join [Environment]::NewLine
            throw "Could not uniquely match the $Role model in /models (best matches=$($unique.Count)). Target='$ModelPath'. Router entries:$([Environment]::NewLine)$discovered"
        }
        $selected = @($unique.Values)[0]
        return $selected.entry
    }

    $textEntry = Find-RouterModelEntry -Entries $routerEntries -ModelPath $resolvedTextModel -ModelsRoot $resolvedModels -Role "Text"
    $visionEntry = $null
    if ($resolvedVisionModel) {
        $visionEntry = Find-RouterModelEntry -Entries $routerEntries -ModelPath $resolvedVisionModel -ModelsRoot $resolvedModels -Role "Vision"
        $visionModalities = @($visionEntry.architecture.input_modalities)
        if ($visionModalities -notcontains "image") {
            throw "The configured Vision model does not advertise image input. Verify its matching mmproj GGUF."
        }
    }
    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", [string]$MaxParallel, "User")
    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", [string]$MaxParallel, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry.id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "Process")
    if ($resolvedVisionModel) {
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", [string]$visionEntry.id, "User")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", [string]$visionModelWeightsMiB, "User")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", [string]$visionEntry.id, "Process")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", [string]$visionModelWeightsMiB, "Process")
    }
    else {
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", $null, "User")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", $null, "User")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_ID", $null, "Process")
        [Environment]::SetEnvironmentVariable("CRAI_VISION_MODEL_WEIGHTS_MIB", $null, "Process")
    }
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", [string]$MoeCacheMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MOE_CACHE_MIB", "0", "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", [string]$MoeCacheMiB, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_VISION_MOE_CACHE_MIB", "0", "Process")
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Max parallel requests: $MaxParallel"
    Write-Host "Text model ID: $($textEntry.id)"
    Write-Host "Text model weights (GGUF): $textModelWeightsMiB MiB"
    if ($resolvedVisionModel) {
        Write-Host "Vision model ID: $($visionEntry.id)"
        Write-Host "Vision model weights (GGUF + mmproj): $visionModelWeightsMiB MiB"
    }
    else {
        Write-Host "Vision model: not configured (Vision/Asset image inference unavailable)"
    }
    Write-Host "CPU MoE offload: $([bool]$EnableCpuMoe); expert GPU cache: $MoeCacheMiB MiB; CPU cache-miss share: $MoeCacheCpuShare"
    Write-Host "File-backed loading: mmap=$supportsLoadMode; lazy tensor loading=$supportsLazyMode"
    if ($resolvedVisionModel) {
        Write-Host "Text context: $TextContextSize · Vision context: $VisionContextSize"
        Write-Host "CRAI_TEXT_MODEL_ID and CRAI_VISION_MODEL_ID were saved to the current Windows user environment. Restart CRAI Backend to apply them."
    }
    else {
        Write-Host "Text context: $TextContextSize · Vision: disabled"
        Write-Host "CRAI_TEXT_MODEL_ID was saved; stale Vision model settings were cleared. Restart CRAI Backend to apply them."
    }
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
    Remove-Item -LiteralPath (Join-Path $runtimeRoot "router.json") -Force -ErrorAction SilentlyContinue
    throw
}
