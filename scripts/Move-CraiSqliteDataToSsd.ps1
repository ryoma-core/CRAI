#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$SourceRoot = 'D:\RYOMA-AI\Data',
    [string]$DestinationRoot = 'C:\RYOMA-AI\Data',
    [string]$BackendService = 'CRAI-Backend',
    [switch]$Apply
)

$ErrorActionPreference = 'Stop'
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)
$DestinationRoot = [IO.Path]::GetFullPath($DestinationRoot)

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run PowerShell as Administrator.'
}
if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "SQLite source directory does not exist: $SourceRoot"
}
$service = Get-Service -Name $BackendService -ErrorAction Stop
if ($service.Status -ne 'Stopped') {
    throw "$BackendService must be stopped before SQLite files are copied. Current state: $($service.Status)"
}

$databaseNames = @('crai_user.db', 'crai_agent.db', 'crai.db')
$sourceFiles = @()
foreach ($name in $databaseNames) {
    $path = Join-Path $SourceRoot $name
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        $sourceFiles += Get-Item -LiteralPath $path
        foreach ($suffix in @('-wal', '-shm')) {
            $sidecar = "$path$suffix"
            if (Test-Path -LiteralPath $sidecar -PathType Leaf) {
                throw "SQLite sidecar exists beside source database: $sidecar. Do not raw-copy a live WAL database. Use SQLite online backup/checkpoint procedure first."
            }
        }
    }
}
if ($sourceFiles.Count -ne $databaseNames.Count) {
    $found = @($sourceFiles | ForEach-Object Name) -join ', '
    throw "Expected all three source databases (crai_user.db, crai_agent.db, crai.db). Found: $found"
}

Write-Host "Source:      $SourceRoot"
Write-Host "Destination: $DestinationRoot"
Write-Host "Backend:     Stopped"
Write-Host 'Mode:        copy with timestamped destination backup; source is never modified.'
$sourceFiles | Select-Object Name, Length, LastWriteTime | Format-Table -AutoSize

if (-not $Apply) {
    Write-Warning 'Dry run only. Re-run with -Apply after reviewing the source inventory.'
    return
}
if (-not $PSCmdlet.ShouldProcess($DestinationRoot, 'Back up existing destination DB files and copy the stopped Backend SQLite databases')) {
    return
}

New-Item -ItemType Directory -Force -Path $DestinationRoot | Out-Null
$backupRoot = Join-Path $DestinationRoot ('.pre-ssd-migration-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
$destinationNames = @($databaseNames | ForEach-Object { Join-Path $DestinationRoot $_ })
$existing = @()
foreach ($destination in $destinationNames) {
    foreach ($candidate in @($destination, "$destination-wal", "$destination-shm")) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $existing += Get-Item -LiteralPath $candidate
        }
    }
}
if ($existing.Count -gt 0) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    foreach ($file in $existing) {
        $backupPath = Join-Path $backupRoot $file.Name
        if ($file.Name.EndsWith('-wal', [StringComparison]::OrdinalIgnoreCase) -or
            $file.Name.EndsWith('-shm', [StringComparison]::OrdinalIgnoreCase)) {
            Move-Item -LiteralPath $file.FullName -Destination $backupPath
        } else {
            Copy-Item -LiteralPath $file.FullName -Destination $backupPath
        }
    }
    Write-Host "Previous destination DB files backed up to: $backupRoot" -ForegroundColor Yellow
    Write-Host 'Stale destination WAL/SHM sidecars were moved into the backup to prevent replay against the replacement database.' -ForegroundColor Yellow
}

foreach ($source in $sourceFiles) {
    $destination = Join-Path $DestinationRoot $source.Name
    Copy-Item -LiteralPath $source.FullName -Destination $destination -Force
    $sourceHash = (Get-FileHash -LiteralPath $source.FullName -Algorithm SHA256).Hash
    $destinationHash = (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
    if ($sourceHash -ne $destinationHash) {
        throw "SHA-256 verification failed for $($source.Name). Source remains intact; destination backup: $backupRoot"
    }
    Write-Host ("Verified {0}: {1:N0} bytes SHA256={2}" -f $source.Name, $source.Length, $sourceHash) -ForegroundColor Green
}

Write-Host 'SQLite file copy completed. No source files were deleted or modified.' -ForegroundColor Green
Write-Host 'Next: configure CRAI_DATA_DIR=C:\RYOMA-AI\Data using Set-CraiKnowledgePaths.ps1, then restart Backend and verify database integrity/counts.'
