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
