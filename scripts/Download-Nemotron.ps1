#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$ModelDirectory,
    [switch]$SkipVisionProjector
)

$ErrorActionPreference = "Stop"

$repositoryRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($ModelDirectory)) {
    $ModelDirectory = Join-Path $repositoryRoot "models\Nemotron-3.5-Bolt-74B-A9B-24GB-GGUF"
}

$modelRepository = "nvidia/NVIDIA-Nemotron-3.5-Bolt-74B-A9B-24GB-GGUF"
$modelFile = "NVIDIA-Nemotron-3.5-Bolt-74B-A9B-24GB.gguf"
$projectorFile = "mmproj-NVIDIA-Nemotron-3.5-Bolt-74B-A9B-24GB.gguf"

$hfCommand = Get-Command "hf" -ErrorAction SilentlyContinue
if ($null -eq $hfCommand) {
    throw "Hugging Face CLI ('hf') was not found. Install it with: py -m pip install -U huggingface_hub"
}

$resolvedDirectory = [System.IO.Path]::GetFullPath($ModelDirectory)
New-Item -ItemType Directory -Path $resolvedDirectory -Force | Out-Null

$driveRoot = [System.IO.Path]::GetPathRoot($resolvedDirectory)
$drive = [System.IO.DriveInfo]::new($driveRoot)
$requiredFreeBytes = 28GB
if ($drive.AvailableFreeSpace -lt $requiredFreeBytes) {
    $availableGiB = [math]::Round($drive.AvailableFreeSpace / 1GB, 2)
    throw "Insufficient free space on $driveRoot. At least 28 GiB is required by this safety check; currently available: $availableGiB GiB. Choose another -ModelDirectory or free disk space."
}

$files = @($modelFile)
if (-not $SkipVisionProjector) {
    $files += $projectorFile
}

Write-Host "Model repository : $modelRepository"
Write-Host "Download folder  : $resolvedDirectory"
Write-Host "Artifacts        : $($files -join ', ')"
Write-Host "The model weights will remain local and are excluded from Git."
Write-Host ""

$arguments = @("download", $modelRepository) + $files + @("--local-dir", $resolvedDirectory)
& $hfCommand.Source @arguments
if ($LASTEXITCODE -ne 0) {
    throw "Hugging Face download failed with exit code $LASTEXITCODE. Re-run the script to resume the download."
}

$expectedFiles = @($modelFile)
if (-not $SkipVisionProjector) {
    $expectedFiles += $projectorFile
}

$missingFiles = @(
    foreach ($file in $expectedFiles) {
        $path = Join-Path $resolvedDirectory $file
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            $file
        }
    }
)

if ($missingFiles.Count -gt 0) {
    throw "Download command completed but expected files are missing: $($missingFiles -join ', ')"
}

Write-Host ""
Write-Host "Download completed. Verified artifacts:"
foreach ($file in $expectedFiles) {
    $path = Join-Path $resolvedDirectory $file
    $item = Get-Item -LiteralPath $path
    Write-Host ("  {0} ({1:N2} GiB)" -f $item.Name, ($item.Length / 1GB))
}
Write-Host ""
Write-Host "No model was loaded and no runtime or database was started."
