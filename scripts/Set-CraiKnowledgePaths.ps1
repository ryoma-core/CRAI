#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$KnowledgeRoot = 'C:\RYOMA-AI\Knowledge',
    [string]$DataRoot = 'C:\RYOMA-AI\Data',
    [string]$RuntimeHome = 'D:\RYOMA-AI',
    [string]$ElasticsearchUrl = 'http://127.0.0.1:9200',
    [bool]$EnableAnn = $true,
    [switch]$RestartBackend
)

$ErrorActionPreference = 'Stop'
$serviceName = 'CRAI-Backend'
$parametersPath = "HKLM:\SYSTEM\CurrentControlSet\Services\$serviceName\Parameters"

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run PowerShell as Administrator.'
}
if (-not [Environment]::Is64BitOperatingSystem) {
    throw 'This script expects 64-bit Windows.'
}
if (-not (Test-Path -LiteralPath $parametersPath)) {
    throw "NSSM parameters were not found for $serviceName."
}

$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
$SourceRoot = Join-Path $KnowledgeRoot 'Sources'
$CatalogRoot = Join-Path $KnowledgeRoot 'Catalog'
$DataRoot = [IO.Path]::GetFullPath($DataRoot)
$RuntimeHome = [IO.Path]::GetFullPath($RuntimeHome)
$ElasticsearchUrl = $ElasticsearchUrl.Trim().TrimEnd('/')
if ($ElasticsearchUrl -notmatch '^https?://[^\s]+
foreach ($requiredDirectory in @($KnowledgeRoot, $SourceRoot, $DataRoot)) {
    if (-not (Test-Path -LiteralPath $requiredDirectory -PathType Container)) {
        throw "Required CRAI directory does not exist: $requiredDirectory"
    }
}

$activePointer = Join-Path $KnowledgeRoot 'State\active-generation.txt'
if (-not (Test-Path -LiteralPath $activePointer -PathType Leaf)) {
    throw "Active Generation pointer is missing: $activePointer"
}
$activeGeneration = (Get-Content -LiteralPath $activePointer -Raw).Trim()
if ([string]::IsNullOrWhiteSpace($activeGeneration) -or
    $activeGeneration -notmatch '^[A-Za-z0-9_-]{1,128}$') {
    throw "Active Generation pointer is invalid: $activePointer"
}
$activeGenerationPath = Join-Path (Join-Path $KnowledgeRoot 'Generations') $activeGeneration
if (-not (Test-Path -LiteralPath $activeGenerationPath -PathType Container)) {
    throw "Active Generation directory is missing: $activeGenerationPath"
}

foreach ($databaseName in @('crai_user.db', 'crai_agent.db', 'crai.db')) {
    $databasePath = Join-Path $DataRoot $databaseName
    if (-not (Test-Path -LiteralPath $databasePath -PathType Leaf)) {
        throw "Required SQLite database is missing from DataRoot: $databasePath"
    }
}

$supportedExtensions = @(
    '.md', '.txt', '.adoc', '.rst', '.rs', '.c', '.cpp', '.h', '.hpp',
    '.py', '.js', '.jsx', '.mjs', '.cjs', '.ts', '.tsx', '.mts', '.cts',
    '.go', '.java', '.cs', '.ps1', '.sh', '.toml', '.yaml', '.yml',
    '.json', '.s', '.asm', '.inc'
)
$sourceFiles = @(Get-ChildItem -LiteralPath $SourceRoot -File -Recurse -ErrorAction Stop |
    Where-Object { $supportedExtensions -contains $_.Extension.ToLowerInvariant() })
if ($sourceFiles.Count -eq 0) {
    throw "Knowledge source directory contains no supported text/code files: $SourceRoot"
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = if ($null -eq $current) { @() } else { @($current) }
$managedNames = @(
    'CRAI_KNOWLEDGE_DIR',
    'CRAI_KNOWLEDGE_SOURCE_DIR',
    'CRAI_KNOWLEDGE_CATALOG_DIR',
    'CRAI_DATA_DIR',
    'CRAI_HOME',
    'CRAI_ELASTICSEARCH_URL',
    'CRAI_KNOWLEDGE_ANN_ENABLED'
)
$updated = @($entries | Where-Object {
    $entry = [string]$_
    $name = ($entry -split '=', 2)[0]
    $managedNames -notcontains $name
})
$updated += "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
$updated += "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
$updated += "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
$updated += "CRAI_DATA_DIR=$DataRoot"
$updated += "CRAI_HOME=$RuntimeHome"
$updated += "CRAI_ELASTICSEARCH_URL=$ElasticsearchUrl"
$updated += "CRAI_KNOWLEDGE_ANN_ENABLED=$([int]$EnableAnn)"

$backupRoot = Join-Path $env:ProgramData 'CRAI\backups\knowledge-paths'
$backupFile = Join-Path $backupRoot ("{0}-environment-{1}.json" -f $serviceName, (Get-Date -Format 'yyyyMMdd-HHmmss'))
$backup = [ordered]@{
    created_at = (Get-Date).ToString('o')
    service = $serviceName
    registry_path = $parametersPath
    previous_app_environment_extra = @($entries)
    previous_machine_environment = @{
        CRAI_KNOWLEDGE_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_DIR', 'Machine')
        CRAI_KNOWLEDGE_SOURCE_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_SOURCE_DIR', 'Machine')
        CRAI_KNOWLEDGE_CATALOG_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_CATALOG_DIR', 'Machine')
        CRAI_DATA_DIR = [Environment]::GetEnvironmentVariable('CRAI_DATA_DIR', 'Machine')
        CRAI_HOME = [Environment]::GetEnvironmentVariable('CRAI_HOME', 'Machine')
        CRAI_ELASTICSEARCH_URL = [Environment]::GetEnvironmentVariable('CRAI_ELASTICSEARCH_URL', 'Machine')
        CRAI_KNOWLEDGE_ANN_ENABLED = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_ANN_ENABLED', 'Machine')
    }
    target = @{
        CRAI_KNOWLEDGE_DIR = $KnowledgeRoot
        CRAI_KNOWLEDGE_SOURCE_DIR = $SourceRoot
        CRAI_KNOWLEDGE_CATALOG_DIR = $CatalogRoot
        CRAI_DATA_DIR = $DataRoot
        CRAI_HOME = $RuntimeHome
        CRAI_ELASTICSEARCH_URL = $ElasticsearchUrl
        CRAI_KNOWLEDGE_ANN_ENABLED = [string][int]$EnableAnn
    }
}

Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Active Generation: $activeGeneration"
Write-Host "SQLite Data root: $DataRoot"
Write-Host "Elasticsearch URL: $ElasticsearchUrl"
Write-Host "Knowledge ANN enabled: $EnableAnn"
Write-Host "Validated supported source files: $($sourceFiles.Count)"

if ($PSCmdlet.ShouldProcess($serviceName, 'Configure Knowledge, SQLite, Elasticsearch and ANN settings in NSSM environment')) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $backup | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $backupFile -Encoding UTF8
    New-Item -ItemType Directory -Force -Path $CatalogRoot | Out-Null
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null

    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_DIR', $KnowledgeRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_SOURCE_DIR', $SourceRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_CATALOG_DIR', $CatalogRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_DATA_DIR', $DataRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_HOME', $RuntimeHome, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_ELASTICSEARCH_URL', $ElasticsearchUrl, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_ANN_ENABLED', [string][int]$EnableAnn, 'Machine')

    Write-Host 'CRAI storage paths configured.' -ForegroundColor Green
    Write-Host "Previous settings backed up to: $backupFile"
    Write-Host 'All unrelated NSSM environment entries were preserved.'
}

if ($RestartBackend -and $PSCmdlet.ShouldProcess($serviceName, 'Restart Backend to apply storage paths')) {
    Restart-Service -Name $serviceName -Force
    Write-Host "$serviceName restarted."
}
elseif (-not $RestartBackend) {
    Write-Host 'Restart CRAI-Backend manually to apply the new paths.'
}
) {
    throw 'ElasticsearchUrl must be a valid http:// or https:// URL.'
}

foreach ($requiredDirectory in @($KnowledgeRoot, $SourceRoot, $DataRoot)) {
    if (-not (Test-Path -LiteralPath $requiredDirectory -PathType Container)) {
        throw "Required CRAI directory does not exist: $requiredDirectory"
    }
}

$activePointer = Join-Path $KnowledgeRoot 'State\active-generation.txt'
if (-not (Test-Path -LiteralPath $activePointer -PathType Leaf)) {
    throw "Active Generation pointer is missing: $activePointer"
}
$activeGeneration = (Get-Content -LiteralPath $activePointer -Raw).Trim()
if ([string]::IsNullOrWhiteSpace($activeGeneration) -or
    $activeGeneration -notmatch '^[A-Za-z0-9_-]{1,128}$') {
    throw "Active Generation pointer is invalid: $activePointer"
}
$activeGenerationPath = Join-Path (Join-Path $KnowledgeRoot 'Generations') $activeGeneration
if (-not (Test-Path -LiteralPath $activeGenerationPath -PathType Container)) {
    throw "Active Generation directory is missing: $activeGenerationPath"
}

foreach ($databaseName in @('crai_user.db', 'crai_agent.db', 'crai.db')) {
    $databasePath = Join-Path $DataRoot $databaseName
    if (-not (Test-Path -LiteralPath $databasePath -PathType Leaf)) {
        throw "Required SQLite database is missing from DataRoot: $databasePath"
    }
}

$supportedExtensions = @(
    '.md', '.txt', '.adoc', '.rst', '.rs', '.c', '.cpp', '.h', '.hpp',
    '.py', '.js', '.jsx', '.mjs', '.cjs', '.ts', '.tsx', '.mts', '.cts',
    '.go', '.java', '.cs', '.ps1', '.sh', '.toml', '.yaml', '.yml',
    '.json', '.s', '.asm', '.inc'
)
$sourceFiles = @(Get-ChildItem -LiteralPath $SourceRoot -File -Recurse -ErrorAction Stop |
    Where-Object { $supportedExtensions -contains $_.Extension.ToLowerInvariant() })
if ($sourceFiles.Count -eq 0) {
    throw "Knowledge source directory contains no supported text/code files: $SourceRoot"
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = if ($null -eq $current) { @() } else { @($current) }
$managedNames = @(
    'CRAI_KNOWLEDGE_DIR',
    'CRAI_KNOWLEDGE_SOURCE_DIR',
    'CRAI_KNOWLEDGE_CATALOG_DIR',
    'CRAI_DATA_DIR',
    'CRAI_HOME'
)
$updated = @($entries | Where-Object {
    $entry = [string]$_
    $name = ($entry -split '=', 2)[0]
    $managedNames -notcontains $name
})
$updated += "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
$updated += "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
$updated += "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
$updated += "CRAI_DATA_DIR=$DataRoot"
$updated += "CRAI_HOME=$RuntimeHome"

$backupRoot = Join-Path $env:ProgramData 'CRAI\backups\knowledge-paths'
$backupFile = Join-Path $backupRoot ("{0}-environment-{1}.json" -f $serviceName, (Get-Date -Format 'yyyyMMdd-HHmmss'))
$backup = [ordered]@{
    created_at = (Get-Date).ToString('o')
    service = $serviceName
    registry_path = $parametersPath
    previous_app_environment_extra = @($entries)
    previous_machine_environment = @{
        CRAI_KNOWLEDGE_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_DIR', 'Machine')
        CRAI_KNOWLEDGE_SOURCE_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_SOURCE_DIR', 'Machine')
        CRAI_KNOWLEDGE_CATALOG_DIR = [Environment]::GetEnvironmentVariable('CRAI_KNOWLEDGE_CATALOG_DIR', 'Machine')
        CRAI_DATA_DIR = [Environment]::GetEnvironmentVariable('CRAI_DATA_DIR', 'Machine')
        CRAI_HOME = [Environment]::GetEnvironmentVariable('CRAI_HOME', 'Machine')
    }
    target = @{
        CRAI_KNOWLEDGE_DIR = $KnowledgeRoot
        CRAI_KNOWLEDGE_SOURCE_DIR = $SourceRoot
        CRAI_KNOWLEDGE_CATALOG_DIR = $CatalogRoot
        CRAI_DATA_DIR = $DataRoot
        CRAI_HOME = $RuntimeHome
    }
}

Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Active Generation: $activeGeneration"
Write-Host "SQLite Data root: $DataRoot"
Write-Host "Validated supported source files: $($sourceFiles.Count)"

if ($PSCmdlet.ShouldProcess($serviceName, 'Configure Knowledge and SQLite paths in NSSM environment')) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $backup | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $backupFile -Encoding UTF8
    New-Item -ItemType Directory -Force -Path $CatalogRoot | Out-Null
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null

    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_DIR', $KnowledgeRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_SOURCE_DIR', $SourceRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_KNOWLEDGE_CATALOG_DIR', $CatalogRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_DATA_DIR', $DataRoot, 'Machine')
    [Environment]::SetEnvironmentVariable('CRAI_HOME', $RuntimeHome, 'Machine')

    Write-Host 'CRAI storage paths configured.' -ForegroundColor Green
    Write-Host "Previous settings backed up to: $backupFile"
    Write-Host 'All unrelated NSSM environment entries were preserved.'
}

if ($RestartBackend -and $PSCmdlet.ShouldProcess($serviceName, 'Restart Backend to apply storage paths')) {
    Restart-Service -Name $serviceName -Force
    Write-Host "$serviceName restarted."
}
elseif (-not $RestartBackend) {
    Write-Host 'Restart CRAI-Backend manually to apply the new paths.'
}
