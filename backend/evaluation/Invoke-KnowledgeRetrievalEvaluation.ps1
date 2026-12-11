[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$CasesFile,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [ValidateRange(1,10)][int]$RepeatCount = 3,
    [ValidateRange(1,20)][int]$DefaultTopK = 5,
    [ValidateRange(0.0,1.0)][double]$MinimumPrecisionAtK = 0.60,
    [ValidateRange(0.0,1.0)][double]$MinimumRecallAtK = 0.60,
    [ValidateRange(0.0,1.0)][double]$MinimumMRR = 0.60,
    [string]$OutputPath = '.\artifacts\knowledge-retrieval-evaluation.json'
)

$ErrorActionPreference = 'Stop'
$casesFullPath = [IO.Path]::GetFullPath($CasesFile)
$evaluationOutputPath = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
if ($evaluationOutputPath.Equals($casesFullPath,[System.StringComparison]::OrdinalIgnoreCase)) {
    throw 'OutputPath must not overwrite the operator-authored JSONL cases file.'
}
if (-not (Test-Path -LiteralPath $casesFullPath -PathType Leaf)) {
    throw "Knowledge evaluation cases file not found: $casesFullPath"
}
$backendUri = $null
if (-not [Uri]::TryCreate($BackendBaseUrl.TrimEnd('/'), [UriKind]::Absolute, [ref]$backendUri)) {
    throw 'BackendBaseUrl must be an absolute HTTP(S) URL.'
}
if ($backendUri.Scheme -ne 'https' -and -not (
    $backendUri.Scheme -eq 'http' -and
    ($backendUri.Host -eq '127.0.0.1' -or $backendUri.Host -eq 'localhost' -or $backendUri.Host -eq '::1')
)) {
    throw 'Knowledge retrieval evaluation requires HTTPS; HTTP is allowed only for localhost.'
}
if ($backendUri.UserInfo -or $backendUri.Query -or $backendUri.Fragment) {
    throw 'BackendBaseUrl must not contain credentials, query, or fragment components.'
}

$cases = [Collections.Generic.List[object]]::new()
$lineNumber = 0
foreach ($line in Get-Content -LiteralPath $casesFullPath) {
    $lineNumber++
    if ([string]::IsNullOrWhiteSpace($line)) { continue }
    try { $case = $line | ConvertFrom-Json -ErrorAction Stop } catch {
        throw "Invalid JSONL at line $($lineNumber): $($_.Exception.Message)"
    }
    $query = [string]$case.query
    if ([string]::IsNullOrWhiteSpace($query) -or $query.Length -gt 2048) {
        throw "Case line $($lineNumber): query must contain 1-2048 characters."
    }
    $expectedPaths = @($case.expected_source_paths | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } | ForEach-Object { ([string]$_).Replace('/','\').TrimStart([char]92) } | Select-Object -Unique)
    $expectedTerms = @($case.expected_terms | Where-Object { -not [string]::IsNullOrWhiteSpace([string]$_) } | ForEach-Object { ([string]$_).Trim() } | Select-Object -Unique)
    if ($expectedPaths.Count -eq 0 -and $expectedTerms.Count -eq 0) {
        throw "Case line $($lineNumber): provide expected_source_paths and/or expected_terms."
    }
    $topK = if ($null -ne $case.top_k) { [int]$case.top_k } else { $DefaultTopK }
    if ($topK -lt 1 -or $topK -gt 20) { throw "Case line $($lineNumber): top_k must be between 1 and 20." }
    $cases.Add([pscustomobject]@{
        case_id = if ($case.case_id) { [string]$case.case_id } else { "case-$lineNumber" }
        query = $query
        expected_source_paths = $expectedPaths
        expected_terms = $expectedTerms
        top_k = $topK
    })
}
if ($cases.Count -lt 1 -or $cases.Count -gt 500) {
    throw 'The JSONL evaluation dataset must contain 1-500 non-empty cases.'
}

Add-Type -AssemblyName System.Net.Http
$client = [System.Net.Http.HttpClient]::new()
$client.Timeout = [TimeSpan]::FromSeconds(60)
$base = $backendUri.GetLeftPart([UriPartial]::Authority).TrimEnd('/')
$started = [DateTime]::UtcNow
$caseReports = [Collections.Generic.List[object]]::new()
$allRounds = [Collections.Generic.List[object]]::new()
$failure = $null

function Invoke-KnowledgeSearch {
    param([string]$Query,[int]$TopK)
    $request = [System.Net.Http.HttpRequestMessage]::new(
        [System.Net.Http.HttpMethod]::Post,
        ($base + '/api/knowledge/search')
    )
    [void]$request.Headers.Accept.ParseAdd('application/json')
    $body = @{ query=$Query; top_k=$TopK } | ConvertTo-Json -Depth 8 -Compress
    $request.Content = [System.Net.Http.StringContent]::new($body,[Text.Encoding]::UTF8,'application/json')
    try {
        $response = $client.SendAsync($request).GetAwaiter().GetResult()
        try {
            $raw = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $parsed = $null
            if ($raw) { try { $parsed = $raw | ConvertFrom-Json -ErrorAction Stop } catch { $parsed = $null } }
            if (-not $response.IsSuccessStatusCode) {
                $message = if ($parsed.error) { [string]$parsed.error } else { $raw }
                throw "Knowledge search HTTP $([int]$response.StatusCode): $message"
            }
            return $parsed
        } finally { $response.Dispose() }
    } finally { $request.Dispose() }
}

function Test-ExpectedPath {
    param([string]$Actual,[string[]]$Expected)
    if ([string]::IsNullOrWhiteSpace($Actual)) { return $false }
    $normalized = $Actual.Replace('/','\').TrimStart([char]92)
    foreach ($candidate in $Expected) {
        if ($normalized.Equals($candidate,[System.StringComparison]::OrdinalIgnoreCase) -or
            $normalized.EndsWith('\' + $candidate,[System.StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Test-ExpectedTerms {
    param([string]$Content,[string[]]$Terms)
    if ($Terms.Count -eq 0) { return $true }
    foreach ($term in $Terms) {
        if ($Content.IndexOf($term,[System.StringComparison]::OrdinalIgnoreCase) -lt 0) { return $false }
    }
    return $true
}

try {
    foreach ($case in $cases) {
        $rounds = [Collections.Generic.List[object]]::new()
        for ($round=1; $round -le $RepeatCount; $round++) {
            $response = Invoke-KnowledgeSearch -Query $case.query -TopK $case.top_k
            $results = @($response.results)
            if ([int]$response.total_results -ne $results.Count) {
                throw "$($case.case_id) round $($round): total_results does not match results array length."
            }
            if ([int]$response.indexed_chunks -le 0) {
                throw "$($case.case_id) round $($round): Knowledge index reports zero indexed chunks."
            }
            $relevantRanks = [Collections.Generic.List[int]]::new()
            $matchedPaths = [Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
            $invalidEvidence = 0
            $chunkIds = [Collections.Generic.List[string]]::new()
            $duplicateChunkIds = 0
            $seenChunkIds = [Collections.Generic.HashSet[string]]::new([System.StringComparer]::Ordinal)
            $rank = 0
            foreach ($item in $results) {
                $rank++
                $chunkId = [string]$item.chunk_id
                $documentId = [string]$item.document_id
                $sourcePath = [string]$item.source_path
                $text = [string]$item.content
                if (-not $chunkId -or -not $documentId -or -not $sourcePath -or -not $text) {
                    $invalidEvidence++
                    continue
                }
                $chunkIds.Add($chunkId)
                if (-not $seenChunkIds.Add($chunkId)) { $duplicateChunkIds++ }
                $pathMatch = if ($case.expected_source_paths.Count -gt 0) {
                    Test-ExpectedPath -Actual $sourcePath -Expected $case.expected_source_paths
                } else { $true }
                $termMatch = Test-ExpectedTerms -Content $text -Terms $case.expected_terms
                $isRelevant = $pathMatch -and $termMatch
                if ($isRelevant) {
                    $relevantRanks.Add($rank)
                    if ($case.expected_source_paths.Count -gt 0) {
                        foreach ($expectedPath in $case.expected_source_paths) {
                            if (Test-ExpectedPath -Actual $sourcePath -Expected @($expectedPath)) {
                                [void]$matchedPaths.Add($expectedPath)
                            }
                        }
                    }
                }
            }
            $precision = [Math]::Round($relevantRanks.Count / [double]$case.top_k, 4)
            $recall = if ($case.expected_source_paths.Count -gt 0) {
                [Math]::Round($matchedPaths.Count / [double]$case.expected_source_paths.Count, 4)
            } else { $null }
            $mrr = if ($relevantRanks.Count -gt 0) { [Math]::Round(1.0 / $relevantRanks[0], 4) } else { 0.0 }
            $roundReport = [pscustomobject]@{
                case_id = $case.case_id
                round = $round
                indexed_chunks = [int]$response.indexed_chunks
                returned_count = $results.Count
                precision_at_k = $precision
                recall_at_k = $recall
                reciprocal_rank = $mrr
                valid_evidence_count = $results.Count - $invalidEvidence
                invalid_evidence_count = $invalidEvidence
                duplicate_chunk_ids = $duplicateChunkIds
                chunk_ids = @($chunkIds)
            }
            $rounds.Add($roundReport)
            $allRounds.Add($roundReport)
        }
        $reference = ($rounds[0].chunk_ids -join '|')
        $stable = @($rounds | Where-Object { ($_.chunk_ids -join '|') -ne $reference }).Count -eq 0
        $stableIndexCount = @($rounds | Select-Object -ExpandProperty indexed_chunks -Unique).Count -eq 1
        $casePrecision = ($rounds | Measure-Object -Property precision_at_k -Average).Average
        $caseMrr = ($rounds | Measure-Object -Property reciprocal_rank -Average).Average
        $recallRounds = @($rounds | Where-Object { $null -ne $_.recall_at_k })
        $caseRecall = if ($recallRounds.Count -gt 0) { ($recallRounds | Measure-Object -Property recall_at_k -Average).Average } else { $null }
        $passed = $stable -and $stableIndexCount -and
            (@($rounds | Where-Object { $_.invalid_evidence_count -gt 0 -or $_.duplicate_chunk_ids -gt 0 }).Count -eq 0) -and
            $casePrecision -ge $MinimumPrecisionAtK -and
            $caseMrr -ge $MinimumMRR -and
            ($null -eq $caseRecall -or $caseRecall -ge $MinimumRecallAtK)
        $caseReports.Add([pscustomobject]@{
            case_id = $case.case_id
            query = $case.query
            top_k = $case.top_k
            expected_source_paths = @($case.expected_source_paths)
            expected_terms = @($case.expected_terms)
            repeat_count = $RepeatCount
            precision_at_k = [Math]::Round($casePrecision,4)
            recall_at_k = if ($null -ne $caseRecall) { [Math]::Round($caseRecall,4) } else { $null }
            mrr = [Math]::Round($caseMrr,4)
            stable_top_k = $stable
            stable_index_count = $stableIndexCount
            passed = $passed
            rounds = @($rounds)
        })
    }
} catch {
    $failure = $_.Exception.Message
} finally {
    $client.Dispose()
}

$precisionValues = @($caseReports | ForEach-Object { $_.precision_at_k })
$recallValues = @($caseReports | Where-Object { $null -ne $_.recall_at_k } | ForEach-Object { $_.recall_at_k })
$mrrValues = @($caseReports | ForEach-Object { $_.mrr })
$averagePrecision = if ($precisionValues.Count) { [Math]::Round(($precisionValues | Measure-Object -Average).Average,4) } else { 0.0 }
$averageRecall = if ($recallValues.Count) { [Math]::Round(($recallValues | Measure-Object -Average).Average,4) } else { $null }
$averageMrr = if ($mrrValues.Count) { [Math]::Round(($mrrValues | Measure-Object -Average).Average,4) } else { 0.0 }
$failedCases = @($caseReports | Where-Object { -not $_.passed })
$status = if ($failure -or $failedCases.Count -gt 0) { 'FAIL' } else { 'PASS' }
$report = [ordered]@{
    schema_version = 1
    test = 'crai_knowledge_retrieval_repeatability_evaluation'
    status = $status
    started_at_utc = $started.ToString('o')
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    backend_base_url = $base
    cases_file = $casesFullPath
    case_count = $cases.Count
    repeat_count = $RepeatCount
    thresholds = @{ precision_at_k=$MinimumPrecisionAtK; recall_at_k=$MinimumRecallAtK; mrr=$MinimumMRR }
    aggregate = @{ mean_precision_at_k=$averagePrecision; mean_recall_at_k=$averageRecall; mean_mrr=$averageMrr; passed_cases=$caseReports.Count-$failedCases.Count; failed_cases=$failedCases.Count }
    cases = @($caseReports)
    rounds = @($allRounds)
    failure = $failure
    limitations = @(
        'This is a read-only retrieval quality and repeatability evaluation. It does not start Knowledge Sync or mutate the index.',
        'Recall is measured only when expected_source_paths are supplied; expected_terms-only cases report precision and MRR.',
        'Stable top-k is measured within this evaluation window. It does not replace a longitudinal memory-retention study across source changes, interrupted Sync, and resume cycles.'
    )
}
$destination = $evaluationOutputPath
$directory = Split-Path -Parent $destination
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Knowledge Retrieval Evaluation: $status"
Write-Host "Mean precision@k=$averagePrecision; Mean Recall=$averageRecall; Mean MRR=$averageMrr"
Write-Host "Report: $destination"
if ($failure) { Write-Error $failure }
if ($status -ne 'PASS') { exit 2 }
