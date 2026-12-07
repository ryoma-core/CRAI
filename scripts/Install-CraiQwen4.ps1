[CmdletBinding()]
param(
    [string]$CraiHome = $(if ($env:CRAI_HOME) { $env:CRAI_HOME } else { "D:\RYOMA-AI" }),
    [string]$HfRepository = "ggml-org/Qwen4-35B-A3B-GGUF",
    [string]$LlamaCppRepository = "ggml-org/llama.cpp",
    [string]$LlamaRuntimeDirectory = "",
    [switch]$SkipLlamaCppUpgrade,
    [switch]$RemoveLegacyModel,
    [switch]$ComputeSha256
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

if ([string]::IsNullOrWhiteSpace($LlamaRuntimeDirectory)) {
    $LlamaRuntimeDirectory = Join-Path $CraiHome "bin\llama.cpp"
}
$modelsRoot = if (-not [string]::IsNullOrWhiteSpace($env:CRAI_MODELS_DIR)) {
    [IO.Path]::GetFullPath($env:CRAI_MODELS_DIR)
}
else {
    [IO.Path]::GetFullPath((Join-Path $CraiHome "Models"))
}
$modelDirectory = Join-Path $modelsRoot "Qwen4-35B-A3B"
$firstShard = "Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf"
$shards = @(
    $firstShard,
    "Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf",
    "Qwen4-35B-A3B-Q4_K_M-00003-of-00003.gguf"
)
$expectedMinimumBytes = 30GB
$requiredFreeBytes = 40GB

function Write-Step([string]$Message) {
    Write-Host ("[QWEN4] {0}" -f $Message) -ForegroundColor Cyan
}
function Assert-NoLlamaServerProcess {
    $running = @(Get-CimInstance Win32_Process -Filter "Name = 'llama-server.exe'" -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
        $details = $running | ForEach-Object { "PID=$($_.ProcessId) Path=$($_.ExecutablePath)" }
        throw ("llama-server is running. Stop CRAI cleanly before replacing llama.cpp. " + ($details -join "; "))
    }
}
function Get-AvailableBytes([string]$Path) {
    $root = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($Path))
    $drive = Get-CimInstance Win32_LogicalDisk -Filter ("DeviceID = '{0}'" -f $root.TrimEnd('\'))
    if (-not $drive) { throw "Could not determine free space for $root" }
    return [uint64]$drive.FreeSpace
}
function Install-LlamaCpp {
    param([string]$Destination)
    $headers = @{ "User-Agent" = "CRAI-Qwen4-Model-Installer" }
    Write-Step "Querying latest stable llama.cpp release..."
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$LlamaCppRepository/releases/latest" -Headers $headers
    $asset = @($release.assets | Where-Object { $_.name -match '^llama-b\d+-bin-win-vulkan-x64\.zip$' } | Select-Object -First 1)
    if ($asset.Count -ne 1) {
        throw "Latest stable release $($release.tag_name) has no Windows x64 Vulkan asset. Existing llama.cpp was not changed."
    }
    $binRoot = Split-Path -Parent $Destination
    New-Item -ItemType Directory -Force -Path $binRoot | Out-Null
    $work = Join-Path $binRoot (".qwen4-llama-install-" + [guid]::NewGuid().ToString("N"))
    $zip = Join-Path $work $asset[0].name
    $extract = Join-Path $work "extract"
    New-Item -ItemType Directory -Force -Path $extract | Out-Null
    try {
        Write-Step ("Downloading llama.cpp {0} Vulkan package..." -f $release.tag_name)
        Invoke-WebRequest -Uri $asset[0].browser_download_url -Headers $headers -OutFile $zip
        Expand-Archive -LiteralPath $zip -DestinationPath $extract -Force
        $server = Get-ChildItem -LiteralPath $extract -Filter "llama-server.exe" -File -Recurse | Select-Object -First 1
        if (-not $server) { throw "The downloaded Vulkan package does not contain llama-server.exe." }
        $help = (& $server.FullName --help 2>&1 | Out-String)
        if ($LASTEXITCODE -ne 0) { throw "Downloaded llama-server --help failed." }
        $required = @("--models-dir", "--models-preset", "--models-max", "--no-models-autoload")
        $missing = @($required | Where-Object { $help -notmatch [regex]::Escape($_) })
        if ($missing.Count -gt 0) {
            throw "Downloaded llama.cpp lacks CRAI router options: $($missing -join ', '). Existing runtime was not changed."
        }
        $staged = Join-Path $binRoot ("llama.cpp.qwen4-stage-" + [guid]::NewGuid().ToString("N"))
        Move-Item -LiteralPath $server.DirectoryName -Destination $staged
        $stagedServer = Join-Path $staged "llama-server.exe"
        if (-not (Test-Path -LiteralPath $stagedServer -PathType Leaf)) {
            $nested = Get-ChildItem -LiteralPath $staged -Filter "llama-server.exe" -File -Recurse | Select-Object -First 1
            if (-not $nested) { throw "Staged llama.cpp package layout is unexpected." }
            $staged = $nested.DirectoryName
            $stagedServer = $nested.FullName
        }
        $backup = $null
        if (Test-Path -LiteralPath $Destination) {
            Assert-NoLlamaServerProcess
            $backup = "$Destination.backup-$((Get-Date).ToString('yyyyMMdd-HHmmss'))"
            Move-Item -LiteralPath $Destination -Destination $backup
        }
        try {
            Move-Item -LiteralPath $staged -Destination $Destination
            $installedServer = Join-Path $Destination "llama-server.exe"
            if (-not (Test-Path -LiteralPath $installedServer -PathType Leaf)) {
                $nestedInstalled = Get-ChildItem -LiteralPath $Destination -Filter "llama-server.exe" -File -Recurse | Select-Object -First 1
                if (-not $nestedInstalled) { throw "Installed llama-server.exe is missing." }
                $installedServer = $nestedInstalled.FullName
            }
            $version = (& $installedServer --version 2>&1 | Out-String).Trim()
            if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($version)) {
                throw "Installed llama-server failed its --version check."
            }
            [Environment]::SetEnvironmentVariable("CRAI_LLAMA_SERVER_PATH", $installedServer, "User")
            $env:CRAI_LLAMA_SERVER_PATH = $installedServer
            Write-Step ("Installed {0}" -f $version)
            if ($backup) { Write-Step ("Previous llama.cpp preserved at {0}" -f $backup) }
        }
        catch {
            if (Test-Path -LiteralPath $Destination) {
                Remove-Item -LiteralPath $Destination -Recurse -Force
            }
            if ($backup -and (Test-Path -LiteralPath $backup)) {
                Move-Item -LiteralPath $backup -Destination $Destination
            }
            throw
        }
    }
    finally {
        if (Test-Path -LiteralPath $work) {
            Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

if (-not (Test-Path -LiteralPath $CraiHome -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $CraiHome | Out-Null
}
New-Item -ItemType Directory -Force -Path $modelsRoot | Out-Null
$freeBytes = Get-AvailableBytes $modelDirectory
if ($freeBytes -lt $requiredFreeBytes) {
    throw ("At least 40 GiB free space is required for the Q4_K_M download. Available: {0:N2} GiB. Existing Qwen3.6 files are preserved." -f ($freeBytes / 1GB))
}

$hf = Get-Command "hf" -ErrorAction SilentlyContinue
if (-not $hf) {
    throw "Hugging Face CLI 'hf' was not found. Install/upgrade huggingface_hub, then reopen PowerShell. No model files were changed."
}
$hfVersion = (& $hf.Source --version 2>&1 | Out-String).Trim()
if ($LASTEXITCODE -ne 0) { throw "Hugging Face CLI version check failed: $hfVersion" }

New-Item -ItemType Directory -Force -Path $modelDirectory | Out-Null
foreach ($shard in $shards) {
    $target = Join-Path $modelDirectory $shard
    if (Test-Path -LiteralPath $target -PathType Leaf) {
        $item = Get-Item -LiteralPath $target
        if ($item.Length -gt 1MB) {
            Write-Step ("Shard already present, keeping it: {0} ({1:N2} GiB)" -f $shard, ($item.Length / 1GB))
            continue
        }
        Remove-Item -LiteralPath $target -Force
    }
    Write-Step ("Downloading {0} from {1}..." -f $shard, $HfRepository)
    & $hf.Source download $HfRepository $shard --revision main --local-dir $modelDirectory
    if ($LASTEXITCODE -ne 0) { throw "Hugging Face download failed for $shard. Existing Qwen3.6 files were preserved." }
}
$missingShards = @($shards | Where-Object { -not (Test-Path -LiteralPath (Join-Path $modelDirectory $_) -PathType Leaf) })
if ($missingShards.Count -gt 0) { throw "Qwen4 shard set is incomplete: $($missingShards -join ', ')" }
$totalBytes = [uint64]0
foreach ($shard in $shards) {
    $item = Get-Item -LiteralPath (Join-Path $modelDirectory $shard)
    if ($item.Length -le 1MB) { throw "Shard is unexpectedly small: $($item.FullName)" }
    $totalBytes += [uint64]$item.Length
}
if ($totalBytes -lt $expectedMinimumBytes) {
    throw ("Qwen4 shard set is smaller than expected ({0:N2} GiB). Do not switch the runtime." -f ($totalBytes / 1GB))
}
$magic = [System.IO.File]::ReadAllBytes((Join-Path $modelDirectory $firstShard))
if ([Text.Encoding]::ASCII.GetString($magic, 0, 4) -ne "GGUF") {
    throw "First shard does not contain GGUF magic. Do not switch the runtime."
}
if ($ComputeSha256) {
    foreach ($shard in $shards) {
        $hash = Get-FileHash -LiteralPath (Join-Path $modelDirectory $shard) -Algorithm SHA256
        Write-Step ("SHA256 {0}: {1}" -f $shard, $hash.Hash)
    }
}
$manifest = [ordered]@{
    model = "Qwen4-35B-A3B"
    repository = $HfRepository
    revision = "main"
    quantization = "Q4_K_M"
    format = "GGUF"
    shards = @($shards | ForEach-Object {
        $file = Get-Item -LiteralPath (Join-Path $modelDirectory $_)
        [ordered]@{ name = $_; size_bytes = [uint64]$file.Length }
    })
    total_size_bytes = $totalBytes
    installed_at = (Get-Date).ToString("o")
    huggingface_cli = $hfVersion
}
$manifestPath = Join-Path $modelDirectory "CRAI_MODEL_MANIFEST.json"
$manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $manifestPath -Encoding UTF8

if (-not $SkipLlamaCppUpgrade) {
    Assert-NoLlamaServerProcess
    Install-LlamaCpp -Destination $LlamaRuntimeDirectory
}
else {
    Write-Warning "llama.cpp upgrade was skipped. The currently installed build must be independently verified to support Qwen4-35B-A3B."
}

$modelPath = Join-Path $modelDirectory $firstShard
[Environment]::SetEnvironmentVariable("CRAI_HOME", $CraiHome, "User")
[Environment]::SetEnvironmentVariable("CRAI_MODELS_DIR", $modelsRoot, "User")
[Environment]::SetEnvironmentVariable("CRAI_TEXT_MODEL_PATH", $modelPath, "User")
[Environment]::SetEnvironmentVariable("CRAI_MODEL", $modelPath, "User")
$env:CRAI_HOME = $CraiHome
$env:CRAI_MODELS_DIR = $modelsRoot
$env:CRAI_TEXT_MODEL_PATH = $modelPath
$env:CRAI_MODEL = $modelPath

Write-Step ("Qwen4 Q4_K_M installed: {0:N2} GiB across three shards." -f ($totalBytes / 1GB))
Write-Step ("Primary shard: {0}" -f $modelPath)
Write-Step ("Model manifest: {0}" -f $manifestPath)
Write-Step "User environment updated: CRAI_MODEL and CRAI_TEXT_MODEL_PATH."

if ($RemoveLegacyModel) {
    $legacyFiles = @(Get-ChildItem -LiteralPath $modelsRoot -File -Filter "Qwen3.6-35B-A3B-Q3*.gguf" -Recurse -ErrorAction SilentlyContinue)
    if ($legacyFiles.Count -eq 0) {
        Write-Warning "No matching Qwen3.6 Q3 GGUF files were found. Nothing was deleted."
    }
    else {
        Write-Host "The following legacy Qwen3.6 Q3 files will be permanently deleted:" -ForegroundColor Yellow
        $legacyFiles | Select-Object Name, Length | Format-Table -AutoSize
        $answer = Read-Host "Type DELETE QWEN3.6 to confirm"
        if ($answer -cne "DELETE QWEN3.6") {
            Write-Warning "Legacy model deletion cancelled. Qwen3.6 files were preserved."
        }
        else {
            foreach ($file in $legacyFiles) {
                Remove-Item -LiteralPath $file.FullName -Force
                Write-Step ("Deleted legacy file: {0}" -f $file.FullName)
            }
        }
    }
}
else {
    Write-Warning "Qwen3.6 files were preserved. Run a Qwen4 load + inference test first; then rerun with -RemoveLegacyModel if you want to reclaim disk space."
}

Write-Host ""
Write-Host "Next steps:" -ForegroundColor Green
Write-Host "  1. Open a new PowerShell session (or use the updated process environment)."
Write-Host "  2. Run scripts\Start-CraiModelRouter.ps1 and verify /health and /models."
Write-Host "  3. Run a real text inference through CRAI and record RAM, VRAM, and tokens/sec."
Write-Host "  4. Run scripts\Test-CraiVisionRuntime.ps1 -ImagePath '<real image path>' to verify Qwen4 image inference."
Write-Host "  5. Keep Qwen3.6 until Qwen4 text and image inference tests pass."
