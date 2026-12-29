[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$KnowledgeRoot = "C:\RYOMA-AI\Knowledge",
    [string]$DataRoot = "C:\RYOMA-AI\Data",
    [string]$RuntimeHome = "D:\RYOMA-AI",
    [switch]$RestartBackend
)

$ErrorActionPreference = "Stop"
$serviceName = "CRAI-Backend"
$parametersPath = "HKLM:\SYSTEM\CurrentControlSet\Services\$serviceName\Parameters"

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run PowerShell as Administrator."
}
if (-not [Environment]::Is64BitOperatingSystem) {
    throw "This script expects 64-bit Windows."
}
if (-not (Test-Path -LiteralPath $parametersPath)) {
    throw "NSSM parameters were not found for $serviceName."
}

$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
$SourceRoot = Join-Path $KnowledgeRoot "Sources"
$CatalogRoot = Join-Path $KnowledgeRoot "Catalog"
$DataRoot = [IO.Path]::GetFullPath($DataRoot)
$RuntimeHome = [IO.Path]::GetFullPath($RuntimeHome)
if (-not (Test-Path -LiteralPath $KnowledgeRoot -PathType Container)) {
    throw "Knowledge root does not exist: $KnowledgeRoot"
}
if (-not (Test-Path -LiteralPath $SourceRoot -PathType Container)) {
    throw "Knowledge source directory does not exist: $SourceRoot"
}
$activePointer = Join-Path $KnowledgeRoot "State\active-generation.txt"
if (-not (Test-Path -LiteralPath $activePointer -PathType Leaf)) {
    throw "Active Generation pointer is missing: $activePointer"
}
$activeGeneration = (Get-Content -LiteralPath $activePointer -Raw).Trim()
if ([string]::IsNullOrWhiteSpace($activeGeneration) -or $activeGeneration -notmatch '^[A-Za-z0-9_-]{1,128}
$supportedExtensions = @(
    ".md", ".txt", ".adoc", ".rst", ".rs", ".c", ".cpp", ".h", ".hpp",
    ".py", ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts",
    ".go", ".java", ".cs", ".ps1", ".sh", ".toml", ".yaml", ".yml",
    ".json", ".s", ".asm", ".inc"
)
$sourceFiles = @(Get-ChildItem -LiteralPath $SourceRoot -File -Recurse -ErrorAction Stop |
    Where-Object { $supportedExtensions -contains $_.Extension.ToLowerInvariant() })
if ($sourceFiles.Count -eq 0) {
    throw "Knowledge source directory contains no supported text/code files: $SourceRoot"
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = if ($null -eq $current) { @() } else { @($current) }
$updated = @($entries | Where-Object {
    $_ -notmatch '^CRAI_KNOWLEDGE_DIR=' -and
    $_ -notmatch '^CRAI_KNOWLEDGE_SOURCE_DIR=' -and
    $_ -notmatch '^CRAI_KNOWLEDGE_CATALOG_DIR=' -and
    $_ -notmatch '^CRAI_DATA_DIR=' -and
    $_ -notmatch '^CRAI_HOME='
})
$updated += "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
$updated += "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
$updated = @($updated | Where-Object {
    $_ -notmatch '^CRAI_DATA_DIR=' -and
    $_ -notmatch '^CRAI_HOME='
})
$updated += "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
$updated += "CRAI_DATA_DIR=$DataRoot"
$updated += "CRAI_HOME=$RuntimeHome"

$backupRoot = Join-Path $env:ProgramData "CRAI\backups\knowledge-paths"
$backupFile = Join-Path $backupRoot ("{0}-environment-{1}.json" -f $serviceName, (Get-Date -Format "yyyyMMdd-HHmmss"))
$backup = [ordered]@{
    created_at = (Get-Date).ToString("o")
    service = $serviceName
    registry_path = $parametersPath
    previous_app_environment_extra = @($entries)
    previous_machine_environment = @{
        CRAI_KNOWLEDGE_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_DIR", "Machine")
        CRAI_KNOWLEDGE_SOURCE_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_SOURCE_DIR", "Machine")
        CRAI_KNOWLEDGE_CATALOG_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_CATALOG_DIR", "Machine")
        CRAI_DATA_DIR = [Environment]::GetEnvironmentVariable("CRAI_DATA_DIR", "Machine")
        CRAI_HOME = [Environment]::GetEnvironmentVariable("CRAI_HOME", "Machine")
    }
    target = @{
        CRAI_KNOWLEDGE_DIR = $KnowledgeRoot
        CRAI_KNOWLEDGE_SOURCE_DIR = $SourceRoot
        CRAI_KNOWLEDGE_CATALOG_DIR = $CatalogRoot
        CRAI_DATA_DIR = $DataRoot
        CRAI_HOME = $RuntimeHome
    }
}

if ($PSCmdlet.ShouldProcess($serviceName, "Configure Knowledge paths in NSSM environment")) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $backup | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $backupFile -Encoding UTF8

    New-Item -ItemType Directory -Force -Path $CatalogRoot | Out-Null
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_DIR", $KnowledgeRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_SOURCE_DIR", $SourceRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_CATALOG_DIR", $CatalogRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_DATA_DIR", $DataRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_HOME", $RuntimeHome, "Machine")
    Write-Host "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
    Write-Host "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
    Write-Host "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
    Write-Host "CRAI_DATA_DIR=$DataRoot"
    Write-Host "CRAI_HOME=$RuntimeHome"
    Write-Host "Validated supported source files: $($sourceFiles.Count)"
    Write-Host "Existing NSSM environment entries were preserved."
    Write-Host "Previous service and machine environment values backed up to: $backupFile"
}

if ($RestartBackend) {
    if ($PSCmdlet.ShouldProcess($serviceName, "Restart Backend to apply Knowledge paths")) {
        Restart-Service -Name $serviceName -Force
        Write-Host "$serviceName restarted."
    }
} else {
    Write-Host "Restart CRAI-Backend manually to apply the new paths."
}
) {
    throw "Active Generation pointer is invalid: $activePointer"
}
$activeGenerationPath = Join-Path (Join-Path $KnowledgeRoot "Generations") $activeGeneration
if (-not (Test-Path -LiteralPath $activeGenerationPath -PathType Container)) {
    throw "Active Generation directory is missing from target Knowledge root: $activeGenerationPath"
}
if (-not (Test-Path -LiteralPath $DataRoot -PathType Container)) {
    throw "SQLite DataRoot does not exist. Run Move-CraiSqliteDataToSsd.ps1 first: $DataRoot"
}
foreach ($databaseName in @("crai_user.db", "crai_agent.db", "crai.db")) {
    if (-not (Test-Path -LiteralPath (Join-Path $DataRoot $databaseName) -PathType Leaf)) {
        throw "Required SQLite database is missing from DataRoot: $databaseName"
    }
}

$supportedExtensions = @(
    ".md", ".txt", ".adoc", ".rst", ".rs", ".c", ".cpp", ".h", ".hpp",
    ".py", ".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts",
    ".go", ".java", ".cs", ".ps1", ".sh", ".toml", ".yaml", ".yml",
    ".json", ".s", ".asm", ".inc"
)
$sourceFiles = @(Get-ChildItem -LiteralPath $SourceRoot -File -Recurse -ErrorAction Stop |
    Where-Object { $supportedExtensions -contains $_.Extension.ToLowerInvariant() })
if ($sourceFiles.Count -eq 0) {
    throw "Knowledge source directory contains no supported text/code files: $SourceRoot"
}

$current = (Get-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$entries = if ($null -eq $current) { @() } else { @($current) }
$updated = @($entries | Where-Object {
    $_ -notmatch '^CRAI_KNOWLEDGE_DIR=' -and
    $_ -notmatch '^CRAI_KNOWLEDGE_SOURCE_DIR=' -and
    $_ -notmatch '^CRAI_KNOWLEDGE_CATALOG_DIR=' -and
    $_ -notmatch '^CRAI_DATA_DIR=' -and
    $_ -notmatch '^CRAI_HOME='
})
$updated += "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
$updated += "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
$updated = @($updated | Where-Object {
    $_ -notmatch '^CRAI_DATA_DIR=' -and
    $_ -notmatch '^CRAI_HOME='
})
$updated += "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
$updated += "CRAI_DATA_DIR=$DataRoot"
$updated += "CRAI_HOME=$RuntimeHome"

$backupRoot = Join-Path $env:ProgramData "CRAI\backups\knowledge-paths"
$backupFile = Join-Path $backupRoot ("{0}-environment-{1}.json" -f $serviceName, (Get-Date -Format "yyyyMMdd-HHmmss"))
$backup = [ordered]@{
    created_at = (Get-Date).ToString("o")
    service = $serviceName
    registry_path = $parametersPath
    previous_app_environment_extra = @($entries)
    previous_machine_environment = @{
        CRAI_KNOWLEDGE_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_DIR", "Machine")
        CRAI_KNOWLEDGE_SOURCE_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_SOURCE_DIR", "Machine")
        CRAI_KNOWLEDGE_CATALOG_DIR = [Environment]::GetEnvironmentVariable("CRAI_KNOWLEDGE_CATALOG_DIR", "Machine")
        CRAI_DATA_DIR = [Environment]::GetEnvironmentVariable("CRAI_DATA_DIR", "Machine")
        CRAI_HOME = [Environment]::GetEnvironmentVariable("CRAI_HOME", "Machine")
    }
    target = @{
        CRAI_KNOWLEDGE_DIR = $KnowledgeRoot
        CRAI_KNOWLEDGE_SOURCE_DIR = $SourceRoot
        CRAI_KNOWLEDGE_CATALOG_DIR = $CatalogRoot
        CRAI_DATA_DIR = $DataRoot
        CRAI_HOME = $RuntimeHome
    }
}

if ($PSCmdlet.ShouldProcess($serviceName, "Configure Knowledge paths in NSSM environment")) {
    New-Item -ItemType Directory -Force -Path $backupRoot | Out-Null
    $backup | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $backupFile -Encoding UTF8

    New-Item -ItemType Directory -Force -Path $CatalogRoot | Out-Null
    New-ItemProperty -LiteralPath $parametersPath -Name AppEnvironmentExtra -PropertyType MultiString -Value $updated -Force | Out-Null
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_DIR", $KnowledgeRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_SOURCE_DIR", $SourceRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_KNOWLEDGE_CATALOG_DIR", $CatalogRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_DATA_DIR", $DataRoot, "Machine")
    [Environment]::SetEnvironmentVariable("CRAI_HOME", $RuntimeHome, "Machine")
    Write-Host "CRAI_KNOWLEDGE_DIR=$KnowledgeRoot"
    Write-Host "CRAI_KNOWLEDGE_SOURCE_DIR=$SourceRoot"
    Write-Host "CRAI_KNOWLEDGE_CATALOG_DIR=$CatalogRoot"
    Write-Host "CRAI_DATA_DIR=$DataRoot"
    Write-Host "CRAI_HOME=$RuntimeHome"
    Write-Host "Validated supported source files: $($sourceFiles.Count)"
    Write-Host "Existing NSSM environment entries were preserved."
    Write-Host "Previous service and machine environment values backed up to: $backupFile"
}

if ($RestartBackend) {
    if ($PSCmdlet.ShouldProcess($serviceName, "Restart Backend to apply Knowledge paths")) {
        Restart-Service -Name $serviceName -Force
        Write-Host "$serviceName restarted."
    }
} else {
    Write-Host "Restart CRAI-Backend manually to apply the new paths."
}
