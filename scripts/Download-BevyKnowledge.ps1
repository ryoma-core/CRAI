param(
    [string]$Version = "v0.20.1",
    [string]$Destination,
    [switch]$Sync,
    [string]$BaseUrl = "http://127.0.0.1:8080"
)

$ErrorActionPreference = "Stop"
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
if ($Version -notmatch '^v?\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?
if ([string]::IsNullOrWhiteSpace($Destination)) {
    $home = if (-not [string]::IsNullOrWhiteSpace($env:CRAI_HOME)) { $env:CRAI_HOME } else { Join-Path $env:USERPROFILE "CRAI" }
    $Destination = Join-Path $home "Knowledge\Sources\Bevy\$($Version.TrimStart('v'))"
}

$headers = @{
    "Accept" = "application/vnd.github+json"
    "User-Agent" = "CRAI-Bevy-Knowledge-Collector"
}
$bevyRepo = "https://api.github.com/repos/bevyengine/bevy"
$websiteRepo = "https://api.github.com/repos/bevyengine/bevy-website"

Write-Host "Collecting Bevy $Version source code, examples, and official learning docs"

# Bevy engine sources and examples are pinned to the exact release tag.
$tag = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/ref/tags/$Version"
$bevyCommitSha = $tag.object.sha
if ($tag.object.type -eq "tag") {
    $tagObject = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/tags/$bevyCommitSha"
    $bevyCommitSha = $tagObject.object.sha
}
$bevyTree = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/trees/$bevyCommitSha?recursive=1"
if ($bevyTree.truncated) { throw "Bevy source tree was truncated; refusing an incomplete collection." }

$bevyFiles = @()
$bevyFiles += $bevyTree.tree | Where-Object {
    $_.type -eq "blob" -and ($_.path -eq "README.md" -or $_.path -eq "docs/cargo_features.md")
}
$categories = @(
    @{ Pattern = "crates/bevy_animation/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_asset/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_gltf/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_scene/src/*.rs"; Limit = 10 },
    @{ Pattern = "examples/animation/*.rs"; Limit = 15 },
    @{ Pattern = "examples/gltf/*.rs"; Limit = 15 },
    @{ Pattern = "examples/3d/*.rs"; Limit = 15 },
    @{ Pattern = "examples/asset/*.rs"; Limit = 10 },
    @{ Pattern = "examples/ecs/*.rs"; Limit = 10 }
)
foreach ($category in $categories) {
    $bevyFiles += $bevyTree.tree | Where-Object {
        $_.type -eq "blob" -and $_.path -like $category.Pattern
    } | Sort-Object path | Select-Object -First $category.Limit
}
$bevyFiles = @($bevyFiles | Sort-Object path -Unique)
if ($bevyFiles.Count -eq 0) { throw "No Bevy source files matched the collection policy." }

# The official learning site is pinned to a concrete commit and kept in a separate folder.
$websiteCommit = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/commits/main"
$websiteSha = $websiteCommit.sha
$websiteTree = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/git/trees/$websiteSha?recursive=1"
if ($websiteTree.truncated) { throw "Bevy website tree was truncated; refusing an incomplete docs collection." }

$websiteFiles = @()
$websiteFiles += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and (
        $_.path -eq "content/learn/migration-guides/0.19-to-0.20.md" -or
        $_.path -like "content/learn/quick-start/*" -or
        $_.path -like "content/learn/book/*"
    )
} | Sort-Object path | Select-Object -First 40
$websiteFiles += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and $_.path -like "learning-code-examples/*.rs" -and
    ($_.path -match "animation|gltf|asset|3d|scene")
} | Sort-Object path | Select-Object -First 40
$websiteFiles = @($websiteFiles | Sort-Object path -Unique)

$Destination = [IO.Path]::GetFullPath($Destination)
$manifestPath = Join-Path $Destination "CRAI_SOURCE_MANIFEST.json"
$previousManifest = $null
if (Test-Path -LiteralPath $manifestPath) {
    try {
        $previousManifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    } catch {
        Write-Warning "Existing Bevy manifest is unreadable; all selected files will be refreshed."
    }
}
$sameBevyCommit = $previousManifest -and $previousManifest.bevy_commit -eq $bevyCommitSha
$sameWebsiteCommit = $previousManifest -and $previousManifest.website_commit -eq $websiteSha
function Get-PreviousFileHash {
    param([object]$Manifest, [string]$RelativePath)
    if ($null -eq $Manifest -or $null -eq $Manifest.file_hashes) { return $null }
    $property = $Manifest.file_hashes.PSObject.Properties[$RelativePath]
    if ($null -eq $property) { return $null }
    return [string]$property.Value
}
$fileHashes = [ordered]@{}
$currentManagedFiles = @(
    @($bevyFiles | ForEach-Object { $_.path }) +
    @($websiteFiles | ForEach-Object { "website/current/$($_.path)" })
)
if ($previousManifest) {
    foreach ($oldRelative in @($previousManifest.files)) {
        if ($currentManagedFiles -contains $oldRelative) { continue }
        $oldTarget = [IO.Path]::GetFullPath((Join-Path $Destination $oldRelative))
        if ($oldTarget.StartsWith($Destination + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $oldTarget -PathType Leaf)) {
            Remove-Item -LiteralPath $oldTarget -Force
        }
    }
}

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
foreach ($file in $bevyFiles) {
    $target = Join-Path $Destination $file.path
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy/$bevyCommitSha/$($file.path)"
    $existingHash = if (Test-Path -LiteralPath $target -PathType Leaf) { (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() } else { $null }
    $previousHash = Get-PreviousFileHash -Manifest $previousManifest -RelativePath $file.path
    if (-not ($sameBevyCommit -and $existingHash -and $previousHash -and $existingHash -eq $previousHash)) {
        Invoke-WebRequest -Headers $headers -Uri $uri -OutFile $target
        Write-Host "Downloaded Bevy source: $($file.path)"
    }
    $fileHashes[$file.path] = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
}
foreach ($file in $websiteFiles) {
    $relativePath = Join-Path (Join-Path "website" "current") $file.path
    $target = Join-Path $Destination $relativePath
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy-website/$websiteSha/$($file.path)"
    $existingHash = if (Test-Path -LiteralPath $target -PathType Leaf) { (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() } else { $null }
    $previousHash = Get-PreviousFileHash -Manifest $previousManifest -RelativePath $relativePath
    if (-not ($sameWebsiteCommit -and $existingHash -and $previousHash -and $existingHash -eq $previousHash)) {
        Invoke-WebRequest -Headers $headers -Uri $uri -OutFile $target
        Write-Host "Downloaded Bevy docs: $($file.path)"
    }
    $fileHashes[$relativePath] = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
}

$manifest = [ordered]@{
    schema_version = 2
    project = "Bevy"
    version = $Version
    bevy_commit = $bevyCommitSha
    website_commit = $websiteSha
    bevy_file_count = $bevyFiles.Count
    website_file_count = $websiteFiles.Count
    source_repository = $bevyRepo
    docs_repository = $websiteRepo
    website_docs_track = "main; latest documentation may target a newer Bevy release"
    files = @($bevyFiles | ForEach-Object { $_.path }) + @($websiteFiles | ForEach-Object { "website/current/$($_.path)" })
    file_hashes = $fileHashes
}
$manifestJson = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($manifestPath, $manifestJson, $Utf8NoBom)
Write-Host "Collected $($bevyFiles.Count) Bevy source files and $($websiteFiles.Count) official docs/examples into $Destination"

if ($Sync) {
    $syncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental CRAI Knowledge sync: $syncUri"
    $syncResult = Invoke-RestMethod -Method Post -Uri $syncUri -TimeoutSec 3600
    if (-not $syncResult.success) {
        throw "Bevy files were collected, but CRAI Knowledge sync did not report success."
    }
    Write-Host "CRAI Knowledge sync completed. Generation: $($syncResult.stats.generation_id)"
}
) {
    throw "Version must be a semantic version tag such as v0.20.1; received: $Version"
}
if (-not $Version.StartsWith('v')) { $Version = "v$Version" }
if ([string]::IsNullOrWhiteSpace($Destination)) {
    $home = if (-not [string]::IsNullOrWhiteSpace($env:CRAI_HOME)) { $env:CRAI_HOME } else { Join-Path $env:USERPROFILE "CRAI" }
    $Destination = Join-Path $home "Knowledge\Sources\Bevy\$($Version.TrimStart('v'))"
}

$headers = @{
    "Accept" = "application/vnd.github+json"
    "User-Agent" = "CRAI-Bevy-Knowledge-Collector"
}
$bevyRepo = "https://api.github.com/repos/bevyengine/bevy"
$websiteRepo = "https://api.github.com/repos/bevyengine/bevy-website"

Write-Host "Collecting Bevy $Version source code, examples, and official learning docs"

# Bevy engine sources and examples are pinned to the exact release tag.
$tag = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/ref/tags/$Version"
$bevyCommitSha = $tag.object.sha
if ($tag.object.type -eq "tag") {
    $tagObject = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/tags/$bevyCommitSha"
    $bevyCommitSha = $tagObject.object.sha
}
$bevyTree = Invoke-RestMethod -Headers $headers -Uri "$bevyRepo/git/trees/$bevyCommitSha?recursive=1"
if ($bevyTree.truncated) { throw "Bevy source tree was truncated; refusing an incomplete collection." }

$bevyFiles = @()
$bevyFiles += $bevyTree.tree | Where-Object {
    $_.type -eq "blob" -and ($_.path -eq "README.md" -or $_.path -eq "docs/cargo_features.md")
}
$categories = @(
    @{ Pattern = "crates/bevy_animation/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_asset/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_gltf/src/*.rs"; Limit = 15 },
    @{ Pattern = "crates/bevy_scene/src/*.rs"; Limit = 10 },
    @{ Pattern = "examples/animation/*.rs"; Limit = 15 },
    @{ Pattern = "examples/gltf/*.rs"; Limit = 15 },
    @{ Pattern = "examples/3d/*.rs"; Limit = 15 },
    @{ Pattern = "examples/asset/*.rs"; Limit = 10 },
    @{ Pattern = "examples/ecs/*.rs"; Limit = 10 }
)
foreach ($category in $categories) {
    $bevyFiles += $bevyTree.tree | Where-Object {
        $_.type -eq "blob" -and $_.path -like $category.Pattern
    } | Sort-Object path | Select-Object -First $category.Limit
}
$bevyFiles = @($bevyFiles | Sort-Object path -Unique)
if ($bevyFiles.Count -eq 0) { throw "No Bevy source files matched the collection policy." }

# The official learning site is pinned to a concrete commit and kept in a separate folder.
$websiteCommit = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/commits/main"
$websiteSha = $websiteCommit.sha
$websiteTree = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/git/trees/$websiteSha?recursive=1"
if ($websiteTree.truncated) { throw "Bevy website tree was truncated; refusing an incomplete docs collection." }

$websiteFiles = @()
$websiteFiles += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and (
        $_.path -eq "content/learn/migration-guides/0.19-to-0.20.md" -or
        $_.path -like "content/learn/quick-start/*" -or
        $_.path -like "content/learn/book/*"
    )
} | Sort-Object path | Select-Object -First 40
$websiteFiles += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and $_.path -like "learning-code-examples/*.rs" -and
    ($_.path -match "animation|gltf|asset|3d|scene")
} | Sort-Object path | Select-Object -First 40
$websiteFiles = @($websiteFiles | Sort-Object path -Unique)

$Destination = [IO.Path]::GetFullPath($Destination)
$manifestPath = Join-Path $Destination "CRAI_SOURCE_MANIFEST.json"
$previousManifest = $null
if (Test-Path -LiteralPath $manifestPath) {
    try {
        $previousManifest = Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json
    } catch {
        Write-Warning "Existing Bevy manifest is unreadable; all selected files will be refreshed."
    }
}
$sameBevyCommit = $previousManifest -and $previousManifest.bevy_commit -eq $bevyCommitSha
$sameWebsiteCommit = $previousManifest -and $previousManifest.website_commit -eq $websiteSha
function Get-PreviousFileHash {
    param([object]$Manifest, [string]$RelativePath)
    if ($null -eq $Manifest -or $null -eq $Manifest.file_hashes) { return $null }
    $property = $Manifest.file_hashes.PSObject.Properties[$RelativePath]
    if ($null -eq $property) { return $null }
    return [string]$property.Value
}
$fileHashes = [ordered]@{}
$currentManagedFiles = @(
    @($bevyFiles | ForEach-Object { $_.path }) +
    @($websiteFiles | ForEach-Object { "website/current/$($_.path)" })
)
if ($previousManifest) {
    foreach ($oldRelative in @($previousManifest.files)) {
        if ($currentManagedFiles -contains $oldRelative) { continue }
        $oldTarget = [IO.Path]::GetFullPath((Join-Path $Destination $oldRelative))
        if ($oldTarget.StartsWith($Destination + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase) -and (Test-Path -LiteralPath $oldTarget -PathType Leaf)) {
            Remove-Item -LiteralPath $oldTarget -Force
        }
    }
}

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
foreach ($file in $bevyFiles) {
    $target = Join-Path $Destination $file.path
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy/$bevyCommitSha/$($file.path)"
    $existingHash = if (Test-Path -LiteralPath $target -PathType Leaf) { (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() } else { $null }
    $previousHash = Get-PreviousFileHash -Manifest $previousManifest -RelativePath $file.path
    if (-not ($sameBevyCommit -and $existingHash -and $previousHash -and $existingHash -eq $previousHash)) {
        Invoke-WebRequest -Headers $headers -Uri $uri -OutFile $target
        Write-Host "Downloaded Bevy source: $($file.path)"
    }
    $fileHashes[$file.path] = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
}
foreach ($file in $websiteFiles) {
    $relativePath = Join-Path (Join-Path "website" "current") $file.path
    $target = Join-Path $Destination $relativePath
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $target) | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy-website/$websiteSha/$($file.path)"
    $existingHash = if (Test-Path -LiteralPath $target -PathType Leaf) { (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() } else { $null }
    $previousHash = Get-PreviousFileHash -Manifest $previousManifest -RelativePath $relativePath
    if (-not ($sameWebsiteCommit -and $existingHash -and $previousHash -and $existingHash -eq $previousHash)) {
        Invoke-WebRequest -Headers $headers -Uri $uri -OutFile $target
        Write-Host "Downloaded Bevy docs: $($file.path)"
    }
    $fileHashes[$relativePath] = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
}

$manifest = [ordered]@{
    schema_version = 2
    project = "Bevy"
    version = $Version
    bevy_commit = $bevyCommitSha
    website_commit = $websiteSha
    bevy_file_count = $bevyFiles.Count
    website_file_count = $websiteFiles.Count
    source_repository = $bevyRepo
    docs_repository = $websiteRepo
    website_docs_track = "main; latest documentation may target a newer Bevy release"
    files = @($bevyFiles | ForEach-Object { $_.path }) + @($websiteFiles | ForEach-Object { "website/current/$($_.path)" })
    file_hashes = $fileHashes
}
$manifestJson = $manifest | ConvertTo-Json -Depth 5
[IO.File]::WriteAllText($manifestPath, $manifestJson, $Utf8NoBom)
Write-Host "Collected $($bevyFiles.Count) Bevy source files and $($websiteFiles.Count) official docs/examples into $Destination"

if ($Sync) {
    $syncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental CRAI Knowledge sync: $syncUri"
    $syncResult = Invoke-RestMethod -Method Post -Uri $syncUri -TimeoutSec 3600
    if (-not $syncResult.success) {
        throw "Bevy files were collected, but CRAI Knowledge sync did not report success."
    }
    Write-Host "CRAI Knowledge sync completed. Generation: $($syncResult.stats.generation_id)"
}
