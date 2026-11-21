[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [switch]$Force
)
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CRAI_KNOWLEDGE_DIR)) {
        $KnowledgeRoot = $env:CRAI_KNOWLEDGE_DIR
    } else {
        $KnowledgeRoot = 'D:\RYOMA-AI\Knowledge'
    }
}

$SourceRoot = Join-Path $KnowledgeRoot 'Sources'
$AssetRoot = Join-Path $KnowledgeRoot 'Assets'
$BlenderDir = Join-Path $SourceRoot 'Blender'
$CharacterDir = Join-Path $SourceRoot 'Character-Creation'
$BevyDir = Join-Path $SourceRoot 'Bevy'
$PackDir = Join-Path $AssetRoot 'Character-Creation\MPFB-AssetPacks'
$SampleDir = Join-Path $AssetRoot 'Blender\Production-Samples'
New-Item -ItemType Directory -Force -Path $SourceRoot,$AssetRoot,$BlenderDir,$CharacterDir,$PackDir,$SampleDir,$BevyDir | Out-Null

function Get-Repository([string]$Url,[string]$Destination) {
    if (Test-Path (Join-Path $Destination '.git')) {
        Write-Host "Repository already exists, leaving local checkout untouched: $Destination" -ForegroundColor Yellow
        return
    }
    if (Test-Path $Destination) {
        throw "Destination exists but is not a Git checkout: $Destination"
    }
    git clone --depth 1 $Url $Destination
    if ($LASTEXITCODE -ne 0) { throw "git clone failed: $Url" }
}
function Get-Download([string]$Url,[string]$Destination) {
    if ((Test-Path $Destination) -and -not $Force) {
        Write-Host "Already downloaded: $Destination" -ForegroundColor Yellow
        return
    }
    Write-Host "Downloading $Url"
    Invoke-WebRequest -Uri $Url -OutFile $Destination
    if (-not (Test-Path $Destination) -or (Get-Item $Destination).Length -eq 0) {
        throw "Download failed or produced an empty file: $Destination"
    }
}

# Blender's manual source is RST/Sphinx and is suitable for local text indexing.
Get-Repository 'https://projects.blender.org/blender/blender-manual.git' (Join-Path $BlenderDir 'blender-manual')

# MPFB2 implementation and technical docs. The Blender extension itself is installed
# from Blender Preferences > Get Extensions by searching for MPFB.
Get-Repository 'https://github.com/makehumancommunity/mpfb2.git' (Join-Path $CharacterDir 'mpfb2-source')

# Bevy engine examples and implementation references. Sparse checkout avoids
# downloading unrelated engine history and assets. Pin to the project's Bevy
# version later when TEA_TIME/Cargo.toml is available.
$BevyRepo = Join-Path $BevyDir 'bevy'
if (-not (Test-Path (Join-Path $BevyRepo '.git'))) {
    if (Test-Path $BevyRepo) { throw "Destination exists but is not a Git checkout: $BevyRepo" }
    git clone --depth 1 --filter=blob:none --sparse https://github.com/bevyengine/bevy.git $BevyRepo
    if ($LASTEXITCODE -ne 0) { throw 'Bevy repository clone failed' }
    git -C $BevyRepo sparse-checkout set examples/3d examples/animation examples/asset examples/gltf crates/bevy_asset crates/bevy_gltf crates/bevy_animation
    if ($LASTEXITCODE -ne 0) { throw 'Bevy sparse checkout configuration failed' }
} else {
    Write-Host "Bevy checkout already exists, leaving it untouched: $BevyRepo" -ForegroundColor Yellow
}

# Blender Python API offline HTML bundle. Default matches the workstation's
# previously reported Blender 5.0.1 installation. Change this if Blender changes.
$BlenderApiVersion = '5.0'
$BlenderApiVersionPath = $BlenderApiVersion.Replace('.', '_')
$ApiZipUrl = "https://docs.blender.org/api/$BlenderApiVersion/blender_python_reference_$BlenderApiVersionPath.zip"
$ApiZipPath = Join-Path $BlenderDir "Blender-Python-API-$BlenderApiVersion.zip"
$ApiExtractDir = Join-Path $BlenderDir "PythonAPI-$BlenderApiVersion"
Get-Download $ApiZipUrl $ApiZipPath
if (-not (Test-Path $ApiExtractDir)) {
    Expand-Archive -LiteralPath $ApiZipPath -DestinationPath $ApiExtractDir
}

# Official MakeHuman/MPFB asset packs. These selected packs are listed as CC0
# by the publisher; retain each pack's own license metadata when ingesting.
$Packs = @(
    @{ Name='makehuman_system_assets_cc0.zip'; Url='https://files.makehumancommunity.org/asset_packs/makehuman_system_assets/makehuman_system_assets_cc0.zip' },
    @{ Name='hair01_cc0.zip'; Url='https://files.makehumancommunity.org/asset_packs/hair01/hair01_cc0.zip' },
    @{ Name='poses01_cc0.zip'; Url='https://files.makehumancommunity.org/asset_packs/poses01/poses01_cc0.zip' },
    @{ Name='faceunits01.zip'; Url='https://files.makehumancommunity.org/functional/faceunits01.zip' },
    @{ Name='visemes01.zip'; Url='https://files.makehumancommunity.org/functional/visemes01.zip' },
    @{ Name='visemes02.zip'; Url='https://files.makehumancommunity.org/functional/visemes02.zip' }
)
foreach ($Pack in $Packs) {
    Get-Download $Pack.Url (Join-Path $PackDir $Pack.Name)
}

@'
# Bevy Asset Documentation

Official docs:
- https://bevy.org/learn/
- https://docs.rs/bevy/latest/bevy/gltf/
- https://docs.rs/bevy/latest/bevy/animation/
- https://docs.rs/bevy/latest/bevy/animation/graph/
- https://github.com/bevyengine/bevy/tree/main/examples/3d
- https://github.com/bevyengine/bevy/tree/main/examples/animation
- https://github.com/bevyengine/bevy/tree/main/examples/asset
- https://github.com/bevyengine/bevy/tree/main/examples/gltf

The adjacent bevy/ checkout contains source examples and implementation references.
Important: pin documentation and examples to the exact version in the game Cargo.toml before treating APIs as project-compatible.
'@ | Set-Content -Encoding UTF8 (Join-Path $BevyDir 'README.md')

@'
# Blender Studio production samples

Browse and download selected project files manually:
- https://www.blender.org/download/demo-files/
- https://studio.blender.org/films/
- https://studio.blender.org/characters/
- https://studio.blender.org/projects/settlers/

Some files are hundreds of MB or several GB. Choose only the scenes/characters relevant to the current learning task and record the per-asset license/attribution before redistributing or using in a commercial game.
'@ | Set-Content -Encoding UTF8 (Join-Path $SampleDir 'SOURCES.md')

Write-Host ''
Write-Host 'Asset knowledge downloads completed.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Indexable sources: $SourceRoot"
Write-Host "Blender docs: $BlenderDir"
Write-Host "Character docs: $CharacterDir"
Write-Host "Bevy examples and engine source: $BevyDir"
Write-Host "Binary asset packs (kept outside text ingestion): $PackDir"
Write-Host "Downloaded documentation/source files are now under Knowledge\Sources."
Write-Host 'Install MPFB inside Blender: Edit > Preferences > Get Extensions > search "MPFB". Then load the downloaded ZIP packs from MPFB > Apply Assets > Library Settings.'
