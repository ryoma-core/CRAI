param(
    [string]$Version = "v0.20.1",
    [string]$Destination
)

$ErrorActionPreference = "Stop"
if ([string]::IsNullOrWhiteSpace($Destination)) {
    $home = if (-not [string]::IsNullOrWhiteSpace($env:CRAI_HOME)) { $env:CRAI_HOME } else { Join-Path $env:USERPROFILE "CRAI" }
    $Destination = Join-Path $home "Knowledge\Sources\Bevy\$($Version.TrimStart('v'))"
}
$repo = "https://api.github.com/repos/bevyengine/bevy"
$headers = @{ "Accept" = "application/vnd.github+json"; "User-Agent" = "CRAI-Bevy-Knowledge-Collector" }

Write-Host "Collecting official Bevy sources for $Version"
$tag = Invoke-RestMethod -Headers $headers -Uri "$repo/git/ref/tags/$Version"
$commitSha = $tag.object.sha
if ($tag.object.type -eq "tag") {
    $tagObject = Invoke-RestMethod -Headers $headers -Uri "$repo/git/tags/$commitSha"
    $commitSha = $tagObject.object.sha
}
$tree = Invoke-RestMethod -Headers $headers -Uri "$repo/git/trees/$commitSha?recursive=1"
if ($tree.truncated) { throw "GitHub tree response was truncated; refusing an incomplete source collection." }

$selected = @()
$selected += $tree.tree | Where-Object { $_.type -eq "blob" -and $_.path -match '^README\.md$|^docs/cargo_features\.md$' }
$categories = @(
    @{ Name = "bevy_animation"; Pattern = '^crates/bevy_animation/src/.*\.rs$'; Limit = 15 },
    @{ Name = "bevy_asset"; Pattern = '^crates/bevy_asset/src/.*\.rs$'; Limit = 15 },
    @{ Name = "bevy_gltf"; Pattern = '^crates/bevy_gltf/src/.*\.rs$'; Limit = 15 },
    @{ Name = "bevy_scene"; Pattern = '^crates/bevy_scene/src/.*\.rs$'; Limit = 10 },
    @{ Name = "animation_examples"; Pattern = '^examples/animation/.*\.rs$'; Limit = 15 },
    @{ Name = "gltf_examples"; Pattern = '^examples/gltf/.*\.rs$'; Limit = 15 },
    @{ Name = "3d_examples"; Pattern = '^examples/3d/.*\.rs$'; Limit = 15 },
    @{ Name = "asset_examples"; Pattern = '^examples/asset/.*\.rs$'; Limit = 10 },
    @{ Name = "ecs_examples"; Pattern = '^examples/ecs/.*\.rs$'; Limit = 10 }
)
foreach ($category in $categories) {
    $selected += $tree.tree | Where-Object {
        $_.type -eq "blob" -and $_.path -match $category.Pattern
    } | Sort-Object path | Select-Object -First $category.Limit
}
$selected = @($selected | Sort-Object path -Unique)
if ($selected.Count -eq 0) { throw "No official Bevy sources matched the collection policy." }

$websiteRepo = "https://api.github.com/repos/bevyengine/bevy-website"
$websiteCommit = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/commits/main"
$websiteSha = $websiteCommit.sha
$websiteTree = Invoke-RestMethod -Headers $headers -Uri "$websiteRepo/git/trees/$websiteSha?recursive=1"
if ($websiteTree.truncated) { throw "Bevy website tree response was truncated; refusing an incomplete docs collection." }
$websiteSelected = @()
$websiteSelected += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and $_.path -match '^content/learn/(quick-start|book|migration-guides)/.*\\.(md|mdx)$|^content/learn/(quick-start|book)\\.(md|mdx)foreach ($file in $selected) {
    $target = Join-Path $Destination $file.path
    $parent = Split-Path -Parent $target
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy/$Version/$($file.path)"
    Invoke-WebRequest -Headers @{ "User-Agent" = "CRAI-Bevy-Knowledge-Collector" } -Uri $uri -OutFile $target
    Write-Host "Downloaded $($file.path)"
}
foreach ($file in $websiteSelected) {
    $relativePath = Join-Path "website" $file.path
    $target = Join-Path $Destination $relativePath
    $parent = Split-Path -Parent $target
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy-website/$websiteSha/$($file.path)"
    Invoke-WebRequest -Headers @{ "User-Agent" = "CRAI-Bevy-Knowledge-Collector" } -Uri $uri -OutFile $target
    Write-Host "Downloaded website/$($file.path)"
}
$manifest = [ordered]@{
    schema_version = 1
    project = "Bevy"
    version = $Version
    commit = $commitSha
    website_commit = $websiteSha
    website_file_count = $websiteSelected.Count
    source_repository = "https://github.com/bevyengine/bevy"
    collected_at_utc = [DateTime]::UtcNow.ToString("o")
    file_count = $selected.Count
    files = @($selected | ForEach-Object { $_.path }) + @($websiteSelected | ForEach-Object { "website/$($_.path)" })
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $Destination "CRAI_SOURCE_MANIFEST.json")
Write-Host "Collected $($selected.Count) official Bevy source files into $Destination"

} | Sort-Object path | Select-Object -First 40
$websiteSelected += $websiteTree.tree | Where-Object {
    $_.type -eq "blob" -and $_.path -match '^learning-code-examples/.*(animation|gltf|asset|3d|scene).*\\.rsforeach ($file in $selected) {
    $target = Join-Path $Destination $file.path
    $parent = Split-Path -Parent $target
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy/$Version/$($file.path)"
    Invoke-WebRequest -Headers @{ "User-Agent" = "CRAI-Bevy-Knowledge-Collector" } -Uri $uri -OutFile $target
    Write-Host "Downloaded $($file.path)"
}
$manifest = [ordered]@{
    schema_version = 1
    project = "Bevy"
    version = $Version
    commit = $commitSha
    source_repository = "https://github.com/bevyengine/bevy"
    collected_at_utc = [DateTime]::UtcNow.ToString("o")
    file_count = $selected.Count
    files = @($selected | ForEach-Object { $_.path })
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $Destination "CRAI_SOURCE_MANIFEST.json")
Write-Host "Collected $($selected.Count) official Bevy source files into $Destination"

} | Sort-Object path | Select-Object -First 40
$websiteSelected = @($websiteSelected | Sort-Object path -Unique)

New-Item -ItemType Directory -Force -Path $Destination | Out-Null
foreach ($file in $selected) {
    $target = Join-Path $Destination $file.path
    $parent = Split-Path -Parent $target
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    $uri = "https://raw.githubusercontent.com/bevyengine/bevy/$Version/$($file.path)"
    Invoke-WebRequest -Headers @{ "User-Agent" = "CRAI-Bevy-Knowledge-Collector" } -Uri $uri -OutFile $target
    Write-Host "Downloaded $($file.path)"
}
$manifest = [ordered]@{
    schema_version = 1
    project = "Bevy"
    version = $Version
    commit = $commitSha
    source_repository = "https://github.com/bevyengine/bevy"
    collected_at_utc = [DateTime]::UtcNow.ToString("o")
    file_count = $selected.Count
    files = @($selected | ForEach-Object { $_.path })
}
$manifest | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $Destination "CRAI_SOURCE_MANIFEST.json")
Write-Host "Collected $($selected.Count) official Bevy source files into $Destination"
