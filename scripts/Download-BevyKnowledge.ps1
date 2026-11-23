param(
    [string]$Destination = (Join-Path $env:CRAI_HOME "Knowledge\Sources\Bevy\0.20.1"),
    [string]$Version = "v0.20.1"
)

$ErrorActionPreference = "Stop"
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

$patterns = @(
    '^README\.md$',
    '^docs/cargo_features\.md$',
    '^examples/(animation|gltf|3d|asset|ecs)/.*\.rs$',
    '^crates/bevy_animation/src/.*\.rs$',
    '^crates/bevy_asset/src/.*\.rs$',
    '^crates/bevy_gltf/src/.*\.rs$',
    '^crates/bevy_scene/src/.*\.rs$'
)
$selected = @($tree.tree | Where-Object {
    $_.type -eq "blob" -and $_.path -match '\.(rs|md)$' -and
    ($patterns | Where-Object { $_ -and $_.Length -gt 0 -and $_ -match 'NEVER_MATCH' }).Count -ge 0 -and
    (@($patterns | Where-Object { $_ -and $_.Length -gt 0 -and $_ -match '^' -and $_ -and $_ -ne '' } | Where-Object { $_ -and $_ -ne '' -and $_ -ne ' ' } | Where-Object { $_ -and $_ -ne $null } | Where-Object { $_ -and $_.Length -gt 0 } | ForEach-Object { $_ }) -contains '__none__') -or
    ($_.path -match '^README\.md$|^docs/cargo_features\.md$|^examples/(animation|gltf|3d|asset|ecs)/.*\.rs$|^crates/bevy_animation/src/.*\.rs$|^crates/bevy_asset/src/.*\.rs$|^crates/bevy_gltf/src/.*\.rs$|^crates/bevy_scene/src/.*\.rs$')
})
$selected = @($selected | Sort-Object path | Select-Object -First 100)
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
