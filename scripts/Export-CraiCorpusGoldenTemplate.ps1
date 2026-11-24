[CmdletBinding()]
param(
    [string]$BaseUrl = "http://127.0.0.1:8080",
    [string]$Filter = "",
    [ValidateRange(1, 2000)]
    [int]$MaxChunks = 500,
    [ValidateRange(1, 200)]
    [int]$PageSize = 200,
    [string]$OutputPath = ".\CRAI-Corpus-Golden-Template.json",
    [ValidateSet("ko","en")]
    [string]$Language = "ko"
)

$ErrorActionPreference = "Stop"
$base = $BaseUrl.TrimEnd("/")
$items = [System.Collections.Generic.List[object]]::new()
$generationId = $null
$offset = 0

while ($items.Count -lt $MaxChunks) {
    $limit = [Math]::Min($PageSize, $MaxChunks - $items.Count)
    $uri = "$base/api/evaluation/ann/corpus-chunks?offset=$offset&limit=$limit"
    if (-not [string]::IsNullOrWhiteSpace($Filter)) {
        $uri += "&filter=$([Uri]::EscapeDataString($Filter))"
    }
    $page = Invoke-RestMethod -Uri $uri -Method Get -TimeoutSec 60
    if ([string]::IsNullOrWhiteSpace([string]$page.generation_id)) {
        throw "Corpus API did not return a Generation ID."
    }
    if ($null -eq $generationId) {
        $generationId = [string]$page.generation_id
    } elseif ($generationId -ne [string]$page.generation_id) {
        throw "Active Knowledge Generation changed during export. Restart the export."
    }

    foreach ($chunk in $page.items) {
        $items.Add([pscustomobject]@{
            query = ""
            language = $Language
            domain = ""
            relevant_chunk_ids = @([string]$chunk.chunk_id)
            rationale = ""
            source_path = [string]$chunk.source_path
            excerpt = [string]$chunk.excerpt
        })
    }

    if (-not $page.has_more) { break }
    $next = [int]$page.next_offset
    if ($next -le $offset) { throw "Corpus API returned a non-advancing next_offset." }
    $offset = $next
}

if ($items.Count -eq 0) {
    throw "No corpus chunks were returned. Check the active Knowledge Generation and filter."
}

$template = [pscustomobject]@{
    schema_version = 1
    expected_generation_id = $generationId
    exported_at_utc = [DateTime]::UtcNow.ToString("o")
    curation_instructions = "Write a retrieval question in query, classify domain, retain only truly relevant Chunk IDs, and explain the relevance in rationale. Do not submit until every case has been reviewed."
    cases = @($items)
}
$fullPath = [IO.Path]::GetFullPath($OutputPath)
$directory = Split-Path -Parent $fullPath
if ($directory) { New-Item -ItemType Directory -Force -Path $directory | Out-Null }
$encoding = [System.Text.UTF8Encoding]::new($false)
[IO.File]::WriteAllText($fullPath, ($template | ConvertTo-Json -Depth 8), $encoding)

Write-Host "Exported $($items.Count) real chunks from Generation $generationId"
Write-Host "Curation template: $fullPath"
Write-Host "The query/domain/rationale fields are intentionally blank. This file is not yet a Golden Dataset."
