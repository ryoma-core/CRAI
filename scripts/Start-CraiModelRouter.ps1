[CmdletBinding()]
param(
    [string]$LlamaServerPath = $(if ($env:CRAI_LLAMA_SERVER_PATH) { $env:CRAI_LLAMA_SERVER_PATH } else { "llama-server.exe" }),
    [string]$ModelsDirectory = $(if ($env:CRAI_MODELS_DIR) { $env:CRAI_MODELS_DIR } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models" } else { "D:\RYOMA-AI\Models" }),
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [string]$TextModelPath = $(if ($env:CRAI_TEXT_MODEL_PATH) { $env:CRAI_TEXT_MODEL_PATH } elseif ($env:CRAI_MODELS_DIR) { Join-Path $env:CRAI_MODELS_DIR "Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" } else { "D:\RYOMA-AI\Models\Qwen4-35B-A3B\Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf" }),
    [ValidateRange(1024, 131072)]
    [int]$TextContextSize = 8192,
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

# Qwen4 GGUFs declare tokenizer.ggml.pre=qwen4. Upstream llama.cpp added
# this tokenizer in PR #33626; b12969 is the first release build containing it.
# Reject older/unknown engines before starting a router that would later report a
# misleading /models/load 404 for a model it cannot actually parse.
$versionOutput = (& $resolvedServer --version 2>&1 | Out-String)
$versionMatch = [regex]::Match($versionOutput, '(?i)\\bb(?<build>\\d{5})\\b')
if (-not $versionMatch.Success) {
    throw "Unable to determine the llama.cpp release build from '$resolvedServer --version'. Qwen4 requires llama.cpp b12969 or newer. Detected output: $($versionOutput.Trim())"
}
$llamaBuild = [int]$versionMatch.Groups['build'].Value
if ($llamaBuild -lt 12969) {
    throw "The selected llama.cpp engine is b$llamaBuild, which predates Qwen4 tokenizer support (b12969). Update the exact executable '$resolvedServer' to b12969 or newer, then rerun this script. No process was started."
}
Write-Host "Verified llama.cpp Qwen4 tokenizer support: b$llamaBuild ($resolvedServer)" -ForegroundColor Green
if (-not (Test-Path -LiteralPath $ModelsDirectory -PathType Container)) {
    throw "Models directory does not exist: $ModelsDirectory"
}
$resolvedModels = (Resolve-Path -LiteralPath $ModelsDirectory).Path
$resolvedTextModel = (Resolve-Path -LiteralPath $TextModelPath -ErrorAction Stop).Path
$modelsPrefix = $resolvedModels.TrimEnd('\') + '\'
if (-not $resolvedTextModel.StartsWith($modelsPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Text model must be located under ModelsDirectory: $resolvedTextModel"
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
$textModelWeightsMiB = [uint64][Math]::Ceiling($textModelBytes / 1MB)
function Get-RouterCanonicalModelId([string]$ModelPath, [string]$ModelsRoot) {
    $parentName = [IO.Path]::GetFileName((Split-Path -Parent $ModelPath))
    if (-not [string]::IsNullOrWhiteSpace($parentName) -and
        -not [string]::Equals((Split-Path -Parent $ModelPath), $ModelsRoot, [StringComparison]::OrdinalIgnoreCase)) {
        return $parentName
    }
    return [IO.Path]::GetFileNameWithoutExtension($ModelPath)
}
$textModelCanonicalId = Get-RouterCanonicalModelId -ModelPath $resolvedTextModel -ModelsRoot $resolvedModels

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
    "[$textModelCanonicalId]",
    "ctx-size = $TextContextSize",
    $textMoePreset
)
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
        schema_version = 1
        process_id = $process.Id
        executable_path = $resolvedServer
        port = $Port
        models_directory = $resolvedModels
        preset_path = $presetPath
        preset_sha256 = (Get-FileHash -LiteralPath $presetPath -Algorithm SHA256).Hash.ToLowerInvariant()
        started_at_utc = $process.StartTime.ToUniversalTime().ToString("o")
        startup_status = "starting"
        model_autoload_enabled = $false
        model_load_state = "not_loaded_by_router_startup"
        runtime_tuning = [ordered]@{
            model_id = $textModelCanonicalId
            model_weights_bytes = $textModelBytes
            model_weights_mib = $textModelWeightsMiB
            context_size = $TextContextSize
            requested_gpu_layers = $GpuLayers
            gpu_auto_fit_enabled = [bool]($AutoFit -and $supportsAutoFit)
            gpu_fit_target_mib = if ($AutoFit -and $supportsAutoFit) { $FitTargetMiB } else { $null }
            cpu_moe_enabled = [bool]$EnableCpuMoe
            moe_cache_mib = if ($EnableCpuMoe) { $MoeCacheMiB } else { 0 }
            moe_cache_cpu_share = if ($EnableCpuMoe) { $MoeCacheCpuShare } else { 0.0 }
            max_parallel = $MaxParallel
            max_loaded_models = $MaxLoadedModels
            mmap_enabled = [bool]$supportsLoadMode
            lazy_loading_enabled = [bool]($supportsLoadMode -and $supportsLazyMode)
            capabilities = [ordered]@{
                fit = [bool]$supportsAutoFit
                cpu_moe = [bool]($helpText -match [regex]::Escape("--cpu-moe"))
                moe_cache_mib = [bool]($helpText -match [regex]::Escape("--moe-cache-mib"))
                moe_cache_cpu_share = [bool]($helpText -match [regex]::Escape("--moe-cache-cpu-share"))
                load_mode = [bool]$supportsLoadMode
                lazy_mode = [bool]$supportsLazyMode
            }
        }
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

                # llama.cpp models-dir assigns the containing model directory
                # as its canonical ID. Prefer that ID so the preset configures
                # the actual discovered model instead of creating alias entries.
                if ($normalizedId -and [string]::Equals($normalizedId, $directoryName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 500
                }
                elseif ($normalizedPath -and (
                    [string]::Equals($normalizedPath, $normalizedTarget, [StringComparison]::OrdinalIgnoreCase) -or
                    [string]::Equals($normalizedPath, $relativeTarget, [StringComparison]::OrdinalIgnoreCase)
                )) {
                    $score = 400
                }
                elseif ($normalizedId -and (
                    [string]::Equals($normalizedId, $relativeTarget, [StringComparison]::OrdinalIgnoreCase) -or
                    [string]::Equals($normalizedId, $normalizedTarget, [StringComparison]::OrdinalIgnoreCase)
                )) {
                    $score = 400
                }
                elseif ($normalizedName -and [string]::Equals($normalizedName, $directoryName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 300
                }
                elseif ($normalizedName -and [string]::Equals($normalizedName, $fileName, [StringComparison]::OrdinalIgnoreCase)) {
                    $score = 200
                }
                elseif ($normalizedId -and [string]::Equals($normalizedId, $fileName, [StringComparison]::OrdinalIgnoreCase)) {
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

    $textEntry = Find-RouterModelEntry -Entries $routerEntries -ModelPath $resolvedTextModel -ModelsRoot $resolvedModels -Role "Generation"
    $visionModalities = @()
    $hasModalityMetadata = $null -ne $textEntry.architecture -and
        $null -ne $textEntry.architecture.input_modalities
    if ($hasModalityMetadata) {
        $visionModalities = @($textEntry.architecture.input_modalities)
    }
    if ($visionModalities.Count -gt 0 -and $visionModalities -notcontains "image") {
        throw "The configured Qwen4 model explicitly reports no image input. Router startup was rolled back; verify the llama.cpp build and model support."
    }
    if ($visionModalities -notcontains "image") {
        Write-Warning "GET /models did not expose image input metadata. Router startup will continue, but image support is NOT verified; run Test-CraiVisionRuntime.ps1 with a real image."
    }

    # Persist the effective model identity and capability-detected tuning profile.
    # This is diagnostic metadata only; it does not alter llama.cpp runtime behavior.
    $routerMetadata.startup_status = "router_ready"
    $routerMetadata.runtime_tuning.model_id = [string]$textEntry.id
    $routerMetadata.runtime_tuning.image_input_metadata_available = [bool]$hasModalityMetadata
    $routerMetadata.runtime_tuning.image_input_modalities = @($visionModalities)
    $metadataTemporaryPath = "$metadataPath.$([guid]::NewGuid().ToString('N')).tmp"
    $routerMetadata | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $metadataTemporaryPath -Encoding UTF8
    Move-Item -LiteralPath $metadataTemporaryPath -Destination $metadataPath -Force

    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", [string]$MaxParallel, "User")
    [Environment]::SetEnvironmentVariable("CRAI_RUNTIME_MAX_IN_FLIGHT", [string]$MaxParallel, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry.id, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_ID", [string]$textEntry.id, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_WEIGHTS_MIB", [string]$textModelWeightsMiB, "Process")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", [string]$MoeCacheMiB, "User")
    [Environment]::SetEnvironmentVariable("CRAI_TEXT_MOE_CACHE_MIB", [string]$MoeCacheMiB, "Process")
    Write-Host "CRAI llama.cpp model router is ready."
    Write-Host "Endpoint: http://127.0.0.1:$Port"
    Write-Host "PID: $($process.Id)"
    Write-Host "Max loaded models: $MaxLoadedModels"
    Write-Host "Max parallel requests: $MaxParallel"
    Write-Host "Unified model ID: $($textEntry.id)"
    Write-Host "Unified model weights (all GGUF shards): $textModelWeightsMiB MiB"
    Write-Host "Image input modalities: $($visionModalities -join ', ')"
    Write-Host "General and Asset profiles use the same Qwen4 model; no model swap is required between profiles."
    Write-Host "CPU MoE offload: $([bool]$EnableCpuMoe); expert GPU cache: $MoeCacheMiB MiB; CPU cache-miss share: $MoeCacheCpuShare"
    Write-Host "File-backed loading: mmap=$supportsLoadMode; lazy tensor loading=$supportsLazyMode"
    Write-Host "Context: $TextContextSize"
    Write-Host "CRAI_TEXT_MODEL_ID was saved. Backend uses it for both General and Asset profiles; restart Backend to apply it."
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
