#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$CraiHome = 'D:\RYOMA-AI',
    [string]$RepositoryRoot = 'D:\SaveProject\AI\CRAI'
)
$ErrorActionPreference = 'Stop'
$values = [ordered]@{
    CRAI_HOME = $CraiHome
    CRAI_REPO = $RepositoryRoot
    CRAI_BACKEND_URL = 'http://127.0.0.1:8080'
    CRAI_RUNTIME_URL = 'http://127.0.0.1:8081'
    CRAI_EMBEDDING_URL = 'http://127.0.0.1:8082'
    CRAI_ELASTICSEARCH_URL = 'http://127.0.0.1:9200'
    CRAI_RUNTIME_SERVICE = 'CRAI-Runtime'
    CRAI_EMBEDDING_SERVICE = 'CRAI-Embedding'
    CRAI_BACKEND_SERVICE = 'CRAI-Backend'
    CRAI_WEB_SERVICE = 'CRAI-Web'
    CRAI_KNOWLEDGE_DIR = 'C:\RYOMA-AI\Knowledge'
    CRAI_KNOWLEDGE_SOURCE_DIR = 'C:\RYOMA-AI\Knowledge\Sources'
    CRAI_KNOWLEDGE_CATALOG_DIR = 'C:\RYOMA-AI\Knowledge\Catalog'
    CRAI_DATA_DIR = 'C:\RYOMA-AI\Data'
}
foreach ($entry in $values.GetEnumerator()) {
    if ($PSCmdlet.ShouldProcess("User environment variable $($entry.Key)", "Set to $($entry.Value)")) {
        [Environment]::SetEnvironmentVariable($entry.Key, [string]$entry.Value, 'User')
        Set-Item -Path ("Env:" + $entry.Key) -Value ([string]$entry.Value)
    }
}
Write-Host 'CRAI user environment configured.' -ForegroundColor Green
$values.GetEnumerator() | ForEach-Object { '{0}={1}' -f $_.Key, $_.Value }
Write-Host 'Open a new PowerShell session for all persistent User variables to be inherited.' -ForegroundColor Yellow
