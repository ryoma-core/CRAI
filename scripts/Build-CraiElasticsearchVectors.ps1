#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$BackendUrl = 'http://127.0.0.1:8080',
    [string]$OutputDirectory = (Join-Path $env:USERPROFILE 'OneDrive\바탕 화면\CRAI-Diagnostics'),
    [switch]$ConfirmLargeBuild
)

$ErrorActionPreference = 'Stop'
$BackendUrl = $BackendUrl.TrimEnd('/')
$statusUrl = "$BackendUrl/api/evaluation/ann/elasticsearch/status"
$buildUrl = "$BackendUrl/api/evaluation/ann/elasticsearch/build"

if (-not $ConfirmLargeBuild) {
    throw 'This operation indexes the full active Generation embedding corpus. Review disk capacity and rerun with -ConfirmLargeBuild to proceed.'
}

if (-not (Test-Path -LiteralPath $OutputDirectory -PathType Container)) {
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$reportPath = Join-Path $OutputDirectory "elasticsearch-vector-build-$stamp.json"

Write-Host "Checking Elasticsearch vector configuration: $statusUrl"
$status = Invoke-RestMethod -Method Get -Uri $statusUrl -TimeoutSec 15
$status | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $reportPath -Encoding UTF8

if ($status.configured -ne $true -or $status.ready -ne $true) {
    throw "Elasticsearch vector provider is not configured: $($status | ConvertTo-Json -Depth 6 -Compress)"
}
if ($status.alias_available -eq $true) {
    Write-Host "Active vector alias already exists for model $($status.model_id). No build was started." -ForegroundColor Green
    Write-Host "Report: $reportPath"
    return
}

Write-Host "Generation: $($status.generation_id)"
Write-Host "Embedding model: $($status.model_id)"
Write-Host 'Starting explicit full-generation Elasticsearch vector build. This can take a long time.'
Write-Host "Build report: $reportPath"

try {
    $response = Invoke-WebRequest -UseBasicParsing -Method Post -Uri $buildUrl -TimeoutSec 7200
    $response.Content | Set-Content -LiteralPath $reportPath -Encoding UTF8
    if ($response.StatusCode -lt 200 -or $response.StatusCode -ge 300) {
        throw "Build endpoint returned HTTP $($response.StatusCode): $($response.Content)"
    }
    Write-Host 'Elasticsearch vector build completed.' -ForegroundColor Green
    Write-Host $response.Content
}
catch {
    $details = [ordered]@{
        failed_at = (Get-Date).ToString('o')
        endpoint = $buildUrl
        error = $_.Exception.Message
        status_code = $null
        response_body = $null
    }
    if ($_.Exception.Response) {
        try { $details.status_code = [int]$_.Exception.Response.StatusCode } catch { }
        try {
            $reader = [IO.StreamReader]::new($_.Exception.Response.GetResponseStream())
            $details.response_body = $reader.ReadToEnd()
            $reader.Dispose()
        } catch { }
    }
    $details | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath $reportPath -Encoding UTF8
    Write-Error "Elasticsearch vector build failed. Diagnostics: $reportPath"
    throw
}
