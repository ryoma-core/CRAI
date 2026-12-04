[CmdletBinding()]
param(
    [string]$KnowledgeRoot = 'D:\RYOMA-AI\Knowledge',
    [switch]$Force
)
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    $KnowledgeRoot = 'D:\RYOMA-AI\Knowledge'
}

$SourceRoot = Join-Path $KnowledgeRoot 'Sources'
$AssetRoot = Join-Path $KnowledgeRoot 'Assets'
$CharacterDir = Join-Path $SourceRoot 'Character-Creation'
$PackDir = Join-Path $AssetRoot 'Character-Creation\MPFB-AssetPacks'
$SampleDir = Join-Path $AssetRoot 'Blender\Production-Samples'
$BlenderSourceDir = Join-Path $SourceRoot 'Asset\Blender'
New-Item -ItemType Directory -Force -Path $SourceRoot,$AssetRoot,$CharacterDir,$PackDir,$SampleDir,$BlenderSourceDir | Out-Null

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

# MPFB2 source is retained as a reusable checkout. Existing local content is
# preserved and never cloned over.
Get-Repository 'https://github.com/makehumancommunity/mpfb2.git' (Join-Path $CharacterDir 'mpfb2-source')

# Blender Manual and Bevy v0.20.1 were already collected by the canonical
# Engineering/Bevy workflows. This script deliberately does not clone them.
# The existing Blender Python API archive is also reused at its inventoried path.
$ApiZipPath = Join-Path $BlenderSourceDir 'Blender-Python-API.zip'
$ApiExtractDir = Join-Path $BlenderSourceDir 'Python-API'
$ApiZipUrl = 'https://docs.blender.org/api/5.0/blender_python_reference_5_0.zip'
if (-not (Test-Path $ApiZipPath) -and -not (Test-Path $ApiExtractDir)) {
    Get-Download $ApiZipUrl $ApiZipPath
}
if ((Test-Path $ApiZipPath) -and -not (Test-Path $ApiExtractDir)) {
    Expand-Archive -LiteralPath $ApiZipPath -DestinationPath $ApiExtractDir
}

# Official MakeHuman/MPFB asset packs. These were not present in the supplied
# file inventory, so they remain the only binary downloads performed here.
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
# Blender Studio production samples

Browse and download selected project files manually:
- https://www.blender.org/download/demo-files/
- https://studio.blender.org/films/
- https://studio.blender.org/characters/
- https://studio.blender.org/projects/settlers/

Some files are hundreds of MB or several GB. Choose only the scenes/characters relevant to the current learning task and record the per-asset license/attribution before redistributing or using in a commercial game.
'@ | Set-Content -Encoding UTF8 (Join-Path $SampleDir 'SOURCES.md')

Write-Host ''
Write-Host 'Remaining Asset downloads completed.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Existing MPFB2 source: $(Join-Path $CharacterDir 'mpfb2-source')"
Write-Host "Existing Blender Python API: $ApiExtractDir"
Write-Host "Missing MPFB asset packs: $PackDir"
Write-Host "Production sample references: $SampleDir"
Write-Host 'Blender Manual and Bevy are intentionally not downloaded by this script; their canonical collections already exist.'
