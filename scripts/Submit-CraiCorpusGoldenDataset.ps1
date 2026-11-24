[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateScript({ Test-Path -LiteralPath $_ -PathType Leaf })]
    [string]$TemplatePath,
    [string]$BaseUrl = "http://127.0.0.1:8080"
)

$ErrorActionPreference = "Stop"
$template = Get-Content -LiteralPath $TemplatePath -Raw | ConvertFrom-Json
if ([string]::IsNullOrWhiteSpace([string]$template.expected_generation_id)) {
    throw "Template has no expected_generation_id. Re-export the active corpus."
}
if (@($template.cases).Count -lt 1 -or @($template.cases).Count -gt 500) {
    throw "The API accepts between 1 and 500 curated cases per dataset."
}

$index = 0
$cases = @($template.cases | ForEach-Object {
    $index++
    if ([string]::IsNullOrWhiteSpace([string]$_.query) -or
        [string]::IsNullOrWhiteSpace([string]$_.language) -or
        [string]::IsNullOrWhiteSpace([string]$_.domain) -or
        [string]::IsNullOrWhiteSpace([string]$_.rationale) -or
        @($_.relevant_chunk_ids).Count -lt 1) {
        throw "Case $index is incomplete. Fill query, language, domain, relevant_chunk_ids, and rationale."
    }
    [pscustomobject]@{
        query = [string]$_.query
        language = [string]$_.language
        domain = [string]$_.domain
        relevant_chunk_ids = @($_.relevant_chunk_ids | ForEach-Object { [string]$_ })
        rationale = [string]$_.rationale
    }
})

$payload = @{
    expected_generation_id = [string]$template.expected_generation_id
    cases = $cases
} | ConvertTo-Json -Depth 8

$response = Invoke-RestMethod -Uri "$($BaseUrl.TrimEnd('/'))/api/evaluation/ann/corpus-datasets" -Method Post -ContentType "application/json; charset=utf-8" -Body ([System.Text.Encoding]::UTF8.GetBytes($payload)) -TimeoutSec 120
$response | ConvertTo-Json -Depth 10
