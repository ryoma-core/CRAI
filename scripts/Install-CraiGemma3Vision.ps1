[CmdletBinding()]
param(
    [string]$ModelsDirectory = $(if ($env:CRAI_MODELS_DIR) { $env:CRAI_MODELS_DIR } elseif ($env:CRAI_HOME) { Join-Path $env:CRAI_HOME "Models" } else { "D:\RYOMA-AI\Models" }),
    [string]$TargetDirectoryName = "Gemma3-4B-Q4_K_M"
)

$ErrorActionPreference = "Stop"

$hf = Get-Command "hf" -ErrorAction SilentlyContinue
if (-not $hf) {
    throw "Hugging Face CLI 'hf' was not found. Install it with: py -m pip install --upgrade huggingface_hub"
}

$targetDirectory = Join-Path $ModelsDirectory $TargetDirectoryName
New-Item -ItemType Directory -Force -Path $targetDirectory | Out-Null

$repo = "ggml-org/gemma-3-4b-it-GGUF"
$requiredFiles = @(
    "gemma-3-4b-it-Q4_K_M.gguf",
    "mmproj-model-f16.gguf"
)

Write-Host "Downloading Gemma 3 4B Q4_K_M and its matching F16 vision projector."
Write-Host "Repository: $repo"
Write-Host "Target: $targetDirectory"

& $hf.Source download $repo @requiredFiles --local-dir $targetDirectory
if ($LASTEXITCODE -ne 0) {
    throw "Hugging Face download failed with exit code $LASTEXITCODE."
}

foreach ($file in $requiredFiles) {
    $path = Join-Path $targetDirectory $file
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Required model artifact was not created: $path"
    }
}

Write-Host "Gemma 3 Vision model files are ready:"
Get-Item -LiteralPath (Join-Path $targetDirectory $requiredFiles[0]), (Join-Path $targetDirectory $requiredFiles[1]) |
    Select-Object Name, Length, FullName |
    Format-Table -AutoSize
Write-Host "Next: start the CRAI model router and copy the exact Vision model ID from GET /models."
