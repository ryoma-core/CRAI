[CmdletBinding()]
param(
    [string]$SourceDirectory = (Join-Path $PSScriptRoot "..\third_party\llama.cpp"),
    [string]$BuildDirectory = (Join-Path $PSScriptRoot "..\third_party\build\llama.cpp-cuda"),
    [string]$Configuration = "Release",
    [switch]$SkipConfigure
)
$ErrorActionPreference = "Stop"
$repositoryRoot = Split-Path -Parent $PSScriptRoot
$lock = Get-Content -LiteralPath (Join-Path $repositoryRoot "third_party\llama.cpp.lock.json") -Raw | ConvertFrom-Json
if (-not (Get-Command git -ErrorAction SilentlyContinue)) { throw "Git is required." }
if (-not (Get-Command cmake -ErrorAction SilentlyContinue)) { throw "CMake is required." }
$sourceDirectory = [IO.Path]::GetFullPath($SourceDirectory)
$buildDirectory = [IO.Path]::GetFullPath($BuildDirectory)
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $sourceDirectory) | Out-Null
if (-not (Test-Path (Join-Path $sourceDirectory ".git"))) {
    if (Test-Path $sourceDirectory) { throw "Source directory exists but is not a Git checkout: $sourceDirectory" }
    git clone --no-checkout $lock.repository $sourceDirectory
    if ($LASTEXITCODE -ne 0) { throw "Failed to clone llama.cpp." }
    git -C $sourceDirectory fetch --depth 1 origin $lock.commit
    if ($LASTEXITCODE -ne 0) { throw "Failed to fetch pinned llama.cpp commit." }
    git -C $sourceDirectory checkout --detach $lock.commit
    if ($LASTEXITCODE -ne 0) { throw "Failed to checkout pinned llama.cpp commit." }
}
$head = (git -C $sourceDirectory rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $head -ne $lock.commit) { throw "llama.cpp revision mismatch: expected $($lock.commit), found $head." }
foreach ($patch in $lock.patch_series) {
    $patchPath = Join-Path $repositoryRoot $patch.path
    if (-not (Test-Path -LiteralPath $patchPath)) { throw "Missing CRAI patch: $patchPath" }
    git -C $sourceDirectory apply --reverse --check $patchPath *> $null
    if ($LASTEXITCODE -eq 0) { Write-Host "Already applied: $($patch.path)"; continue }
    git -C $sourceDirectory apply --check $patchPath
    if ($LASTEXITCODE -ne 0) { throw "Patch does not apply cleanly: $($patch.path)" }
    git -C $sourceDirectory apply $patchPath
    if ($LASTEXITCODE -ne 0) { throw "Patch application failed: $($patch.path)" }
    Write-Host "Applied: $($patch.path)"
}
if (-not $SkipConfigure) {
    $configureArgs = @("-S", $sourceDirectory, "-B", $buildDirectory, "-G", "Visual Studio 17 2022", "-A", "x64", "-DGGML_CUDA=ON", "-DLLAMA_BUILD_SERVER=ON", "-DLLAMA_BUILD_TESTS=OFF", "-DLLAMA_BUILD_EXAMPLES=OFF", "-DCMAKE_BUILD_TYPE=$Configuration")
    cmake @configureArgs
    if ($LASTEXITCODE -ne 0) { throw "CMake configuration failed. Verify Visual Studio 2022 and CUDA Toolkit." }
}
cmake --build $buildDirectory --config $Configuration --target llama-server --parallel
if ($LASTEXITCODE -ne 0) { throw "llama-server build failed." }
$serverCandidates = @((Join-Path $buildDirectory "bin\$Configuration\llama-server.exe"), (Join-Path $buildDirectory "bin\llama-server.exe"))
$serverPath = $serverCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $serverPath) { throw "llama-server.exe was not found under $buildDirectory." }
Write-Host "CRAI-instrumented llama.cpp build ready: $serverPath"
Write-Host "The /props endpoint exposes crai_native_telemetry.kv when an instrumented context is active."
