#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$SourceRoot = 'D:\RYOMA-AI\Knowledge',
    [string]$DestinationRoot = 'C:\RYOMA-AI\Knowledge',
    [string]$BackendUrl = 'http://127.0.0.1:8080',
    [switch]$SkipNavigationSync
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run PowerShell as Administrator. The Backend NSSM environment must be updated.'
}

$SourceRoot = [IO.Path]::GetFullPath($SourceRoot).TrimEnd('\')
$DestinationRoot = [IO.Path]::GetFullPath($DestinationRoot).TrimEnd('\')
if ($SourceRoot.Equals($DestinationRoot, [StringComparison]::OrdinalIgnoreCase)) {
    throw 'SourceRoot and DestinationRoot must be different.'
}
if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "Knowledge source root does not exist: $SourceRoot"
}
if ($DestinationRoot.StartsWith($SourceRoot + '\', [StringComparison]::OrdinalIgnoreCase) -or
    $SourceRoot.StartsWith($DestinationRoot + '\', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'SourceRoot and DestinationRoot must not contain one another.'
}
$sourceDirectories = @('Sources', 'Generations', 'Catalog', 'State')
foreach ($directory in $sourceDirectories) {
    if (-not (Test-Path -LiteralPath (Join-Path $SourceRoot $directory) -PathType Container)) {
        throw "Required Knowledge directory is missing: $directory"
    }
}
$activePointer = Join-Path $SourceRoot 'State\active-generation.txt'
if (-not (Test-Path -LiteralPath $activePointer -PathType Leaf)) {
    throw "Active Generation pointer is missing: $activePointer"
}
$activeGeneration = (Get-Content -LiteralPath $activePointer -Raw).Trim()
if ([string]::IsNullOrWhiteSpace($activeGeneration) -or $activeGeneration -notmatch '^[A-Za-z0-9_-]{1,128}$') {
    throw 'Active Generation pointer is empty or invalid. Migration stopped.'
}
$activeGenerationPath = Join-Path (Join-Path $SourceRoot 'Generations') $activeGeneration
if (-not (Test-Path -LiteralPath $activeGenerationPath -PathType Container)) {
    throw "Active Generation directory does not exist: $activeGenerationPath"
}

Write-Host "Source:      $SourceRoot"
Write-Host "Destination: $DestinationRoot"
Write-Host "Active Generation: $activeGeneration"
Write-Host 'Copy mode: mirror-safe additive copy; destination-only files are preserved.'
if (-not $PSCmdlet.ShouldProcess($DestinationRoot, 'Copy Knowledge data from HDD to SSD and switch Backend path')) {
    return
}

New-Item -ItemType Directory -Force -Path $DestinationRoot | Out-Null
$robocopyArgs = @(
    $SourceRoot, $DestinationRoot, '/E', '/COPY:DAT', '/DCOPY:DAT',
    '/R:2', '/W:2', '/MT:16', '/XJ', '/NP', '/NFL', '/NDL'
)
& robocopy.exe @robocopyArgs
$robocopyExitCode = $LASTEXITCODE
if ($robocopyExitCode -ge 8) {
    throw "Robocopy failed with exit code $robocopyExitCode. Source remains intact; do not switch Backend path."
}

function Get-TreeSummary {
    param([string]$Path)
    $files = @(Get-ChildItem -LiteralPath $Path -File -Recurse -Force -ErrorAction Stop)
    [pscustomobject]@{
        FileCount = [long]$files.Count
        TotalBytes = [long](($files | Measure-Object -Property Length -Sum).Sum)
    }
}
$sourceSummary = Get-TreeSummary -Path $SourceRoot
$destinationSummary = Get-TreeSummary -Path $DestinationRoot
if ($sourceSummary.FileCount -ne $destinationSummary.FileCount -or
    $sourceSummary.TotalBytes -ne $destinationSummary.TotalBytes) {
    throw ("Copy verification failed. Source files/bytes={0}/{1}; destination={2}/{3}. Backend path was not changed." -f
        $sourceSummary.FileCount, $sourceSummary.TotalBytes,
        $destinationSummary.FileCount, $destinationSummary.TotalBytes)
}
$destinationActive = Join-Path (Join-Path $DestinationRoot 'Generations') $activeGeneration
if (-not (Test-Path -LiteralPath $destinationActive -PathType Container)) {
    throw 'Active Generation is absent from the SSD destination. Backend path was not changed.'
}
Write-Host ("Copy verified: {0} files, {1:N0} bytes; robocopy exit={2}" -f
    $destinationSummary.FileCount, $destinationSummary.TotalBytes, $robocopyExitCode) -ForegroundColor Green

$setPathsScript = Join-Path $PSScriptRoot 'Set-CraiKnowledgePaths.ps1'
if (-not (Test-Path -LiteralPath $setPathsScript -PathType Leaf)) {
    throw "Knowledge path configuration script is missing: $setPathsScript"
}
& $setPathsScript -KnowledgeRoot $DestinationRoot -RestartBackend
if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
    throw "Knowledge path configuration failed with exit code $LASTEXITCODE"
}

$healthDeadline = [DateTime]::UtcNow.AddMinutes(3)
$backendReady = $false
while ([DateTime]::UtcNow -lt $healthDeadline) {
    try {
        $health = Invoke-RestMethod -Method Get -Uri ($BackendUrl.TrimEnd('/') + '/health') -TimeoutSec 5
        $backendReady = $true
        break
    } catch {
        Start-Sleep -Seconds 2
    }
}
if (-not $backendReady) {
    throw "Backend did not become healthy after restart. Data remains on both drives. Check CRAI-Backend logs before retrying."
}

if (-not $SkipNavigationSync) {
    $navigationUri = $BackendUrl.TrimEnd('/') + '/api/navigation/sync'
    $navigationResult = Invoke-RestMethod -Method Post -Uri $navigationUri -TimeoutSec 300
    Write-Host 'Navigation Catalog synchronization response:' -ForegroundColor Cyan
    $navigationResult | ConvertTo-Json -Depth 8
}
Write-Host 'Knowledge SSD migration completed. The original HDD copy was intentionally retained.' -ForegroundColor Green
Write-Host 'After verifying Knowledge Search and Navigation, archive or remove the HDD copy manually; this script never deletes it.'
