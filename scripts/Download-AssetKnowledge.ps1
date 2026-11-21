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
        $CraiHome = if ([string]::IsNullOrWhiteSpace($env:CRAI_HOME)) { 'C:\RYOMA-AI' } else { $env:CRAI_HOME }
        $KnowledgeRoot = Join-Path $CraiHome 'Knowledge'
    }
}

$BlenderDir = Join-Path $KnowledgeRoot 'Blender'
$CharacterDir = Join-Path $KnowledgeRoot 'Character-Creation'
$PackDir = Join-Path $CharacterDir 'MPFB-AssetPacks'
$SampleDir = Join-Path $BlenderDir 'Production-Samples'
$BevyDir = Join-Path $KnowledgeRoot 'Bevy'
New-Item -ItemType Directory -Force -Path $BlenderDir,$CharacterDir,$PackDir,$SampleDir,$BevyDir | Out-Null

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
- https://docs.rs/bevy/latest/bevy/gltf/
- https://docs.rs/bevy/latest/bevy/animation/
- https://docs.rs/bevy/latest/bevy/animation/graph/
- https://bevy.org/learn/

Important: use the version matching the actual TEA_TIME Cargo.toml. The links above track latest docs and may be newer than the game project.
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
Write-Host "Blender docs: $BlenderDir"
Write-Host "Character docs/assets: $CharacterDir"
Write-Host "Bevy docs: $BevyDir"
Write-Host 'Install MPFB inside Blender: Edit > Preferences > Get Extensions > search "MPFB". Then load the downloaded ZIP packs from MPFB > Apply Assets > Library Settings.'
