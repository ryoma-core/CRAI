[CmdletBinding()]
param(
    [string]$Destination = (Join-Path $PSScriptRoot "..\third_party\llama.cpp"),
    [switch]$Build,
    [string]$BuildDirectory = "build-crai-cuda"
)
$ErrorActionPreference = "Stop"

$LockPath = Join-Path $PSScriptRoot "..\third_party\llama.cpp.lock.json"
$Lock = Get-Content -LiteralPath $LockPath -Raw | ConvertFrom-Json
$Repository = [string]$Lock.repository
$Commit = [string]$Lock.commit
$Tag = [string]$Lock.tag
if ($Commit -notmatch '^[0-9a-f]{40}$') { throw "Invalid pinned llama.cpp commit in lock file." }
if ($Tag -notmatch '^b[0-9]+$') { throw "Invalid pinned llama.cpp release tag in lock file." }

$Git = Get-Command git -ErrorAction Stop
$CMake = if ($Build) { Get-Command cmake -ErrorAction Stop } else { $null }
$Destination = [IO.Path]::GetFullPath($Destination)
$Parent = Split-Path -Parent $Destination
if (-not (Test-Path -LiteralPath $Parent)) {
    New-Item -ItemType Directory -Path $Parent -Force | Out-Null
}
if (Test-Path -LiteralPath $Destination) {
    if (-not (Test-Path -LiteralPath (Join-Path $Destination ".git"))) {
        throw "Destination exists but is not a Git repository: $Destination"
    }
    $ExistingOrigin = (& $Git.Source -C $Destination remote get-url origin 2>$null).Trim()
    if ($LASTEXITCODE -ne 0 -or $ExistingOrigin -ne $Repository) {
        throw "Existing repository origin does not match the lock file."
    }
} else {
    & $Git.Source clone --filter=blob:none --no-checkout $Repository $Destination
    if ($LASTEXITCODE -ne 0) { throw "Failed to clone pinned llama.cpp repository." }
}
& $Git.Source -C $Destination fetch --depth 1 origin "refs/tags/$Tag:refs/tags/$Tag"
if ($LASTEXITCODE -ne 0) { throw "Failed to fetch pinned llama.cpp release tag $Tag." }
$TagCommit = (& $Git.Source -C $Destination rev-list -n 1 $Tag).Trim()
if ($LASTEXITCODE -ne 0 -or $TagCommit -ne $Commit) {
    throw "Release tag $Tag does not resolve to locked commit $Commit (actual: $TagCommit)."
}
& $Git.Source -C $Destination checkout --detach $Commit
if ($LASTEXITCODE -ne 0) { throw "Failed to checkout pinned llama.cpp commit." }
$ActualCommit = (& $Git.Source -C $Destination rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0 -or $ActualCommit -ne $Commit) {
    throw "Pinned source verification failed. Expected $Commit, got $ActualCommit."
}

$PatchRoot = Join-Path $PSScriptRoot "..\third_party\patches\llama.cpp"
$PatchFiles = @(
    "0001-crai-kv-allocator-telemetry.patch",
    "0002-crai-moe-cache-telemetry.patch",
    "0003-crai-context-telemetry-export.patch",
    "0004-crai-moe-telemetry-synchronization.patch"
)
$PatchHashes = @()
foreach ($PatchFile in $PatchFiles) {
    $PatchPath = Join-Path $PatchRoot $PatchFile
    if (-not (Test-Path -LiteralPath $PatchPath -PathType Leaf)) {
        throw "Required CRAI llama.cpp patch is missing: $PatchPath"
    }
    & $Git.Source -C $Destination apply --reverse --check $PatchPath 2>$null
    $PatchAlreadyApplied = ($LASTEXITCODE -eq 0)
    if (-not $PatchAlreadyApplied) {
        & $Git.Source -C $Destination apply --check $PatchPath
        if ($LASTEXITCODE -ne 0) { throw "CRAI patch $PatchFile does not apply cleanly to pinned llama.cpp source." }
        & $Git.Source -C $Destination apply $PatchPath
        if ($LASTEXITCODE -ne 0) { throw "Failed to apply CRAI patch $PatchFile." }
    }
    $PatchHashes += [pscustomobject]@{
        file = $PatchFile
        sha256 = (Get-FileHash -LiteralPath $PatchPath -Algorithm SHA256).Hash.ToLowerInvariant()
        already_applied = $PatchAlreadyApplied
    }
}

Write-Host "Verified llama.cpp source: $ActualCommit ($Tag)" -ForegroundColor Green
Write-Host "CRAI patches: $($PatchHashes.Count) verified" -ForegroundColor Green
Write-Host "Source directory: $Destination"
if (-not $Build) {
    Write-Host "Source acquisition only. Re-run with -Build after reviewing the Windows toolchain." -ForegroundColor Yellow
    return
}

$BuildPath = Join-Path $Destination $BuildDirectory
$ConfigureArgs = @(
    "-S", $Destination,
    "-B", $BuildPath,
    "-G", "Visual Studio 17 2022",
    "-A", "x64",
    "-DCMAKE_BUILD_TYPE=Release",
    "-DGGML_CUDA=ON",
    "-DLLAMA_BUILD_SERVER=ON",
    "-DLLAMA_BUILD_TESTS=OFF",
    "-DLLAMA_BUILD_EXAMPLES=OFF"
)
& $CMake.Source @ConfigureArgs
if ($LASTEXITCODE -ne 0) { throw "llama.cpp CMake configuration failed." }
& $CMake.Source --build $BuildPath --config Release --target llama-server --parallel
if ($LASTEXITCODE -ne 0) { throw "llama-server build failed." }

$Server = Get-ChildItem -LiteralPath $BuildPath -Filter "llama-server.exe" -Recurse -File |
    Sort-Object FullName |
    Select-Object -First 1
if (-not $Server) { throw "Build completed but llama-server.exe was not found." }
$Hash = (Get-FileHash -LiteralPath $Server.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
[pscustomobject]@{
    source_commit = $ActualCommit
    patches = $PatchHashes
    release_tag = $Tag
    build_directory = $BuildPath
    server_path = $Server.FullName
    server_sha256 = $Hash
    build_options = $ConfigureArgs
} | ConvertTo-Json -Depth 5
