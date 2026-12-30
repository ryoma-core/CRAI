[CmdletBinding()]
param(
    [Parameter(Position=0)][string]$Question,
    [string]$QuestionFile,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [string]$RuntimeDirectory = 'D:\RYOMA-AI\runtime',
    [ValidateRange(30,3600)][int]$TimeoutSeconds = 1200,
    [ValidateRange(1,10)][int]$PollIntervalSeconds = 2,
    [string]$OutputDirectory = (Join-Path ([Environment]::GetFolderPath('Desktop')) 'CRAI-Diagnostics')
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$BaseUrl = $BaseUrl.TrimEnd('/')
if ($QuestionFile) {
    if (-not (Test-Path -LiteralPath $QuestionFile -PathType Leaf)) { throw "Question file not found: $QuestionFile" }
    $Question = Get-Content -LiteralPath $QuestionFile -Raw -Encoding UTF8
}
if ([string]::IsNullOrWhiteSpace($Question)) { throw 'Pass a question argument or -QuestionFile.' }
$Question = $Question.Trim()
if ($Question.Length -gt 100000) { throw 'Question exceeds 100,000 characters.' }
Invoke-RestMethod -Method Get -Uri "$BaseUrl/health" -TimeoutSec 15 | Out-Null

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$bundle = Join-Path $OutputDirectory $stamp
New-Item -ItemType Directory -Path $bundle -Force | Out-Null
$startedAt = Get-Date
$logPaths = @((Join-Path $RuntimeDirectory 'crai-backend.log'), (Join-Path $RuntimeDirectory 'crai-backend-error.log'))
$offsets = @{}
foreach ($logPath in $logPaths) {
    $offsets[$logPath] = if (Test-Path -LiteralPath $logPath -PathType Leaf) { (Get-Item -LiteralPath $logPath).Length } else { [int64]0 }
}

# This is the same non-streaming POST /api/chat contract used by the CRAI Web client.
$body = @{ messages = @(@{ role='user'; content=$Question }); stream=$false; temperature=0.2 } | ConvertTo-Json -Depth 8 -Compress
$job = Start-Job -ArgumentList $BaseUrl, $body, $TimeoutSeconds -ScriptBlock {
    param($Url,$JsonBody,$Timeout)
    try {
        $result = Invoke-RestMethod -Method Post -Uri "$Url/api/chat" -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($JsonBody)) -TimeoutSec $Timeout
        [pscustomobject]@{ ok=$true; result=$result; error=$null }
    } catch {
        $message = $_.Exception.Message
        $statusCode = $null
        $statusDescription = $null
        $responseBody = $null
        $response = $_.Exception.Response
        if ($null -ne $response) {
            try {
                $statusCode = [int]$response.StatusCode
                $statusDescription = [string]$response.StatusDescription
                $responseStream = $response.GetResponseStream()
                if ($null -ne $responseStream) {
                    $streamReader = [IO.StreamReader]::new($responseStream)
                    try { $responseBody = $streamReader.ReadToEnd() }
                    finally { $streamReader.Dispose() }
                }
            } catch {
                $responseBody = "Unable to read HTTP error response: $($_.Exception.Message)"
            }
        }
        [pscustomobject]@{
            ok=$false
            result=$null
            error=$message
            status_code=$statusCode
            status_description=$statusDescription
            response_body=$responseBody
        }
    }
}
$captured = [Collections.Generic.List[string]]::new()
$pattern = 'CRAI_CHAT_PERF|CRAI_CHAT_REVIEW|CRAI_CHAT_GATE|CRAI retrieval trace|CRAI retrieval stage|CRAI workspace stage|RetrievalRun persistence|retrieval-run-persist|SQLite Writer|SQLite writer|lease lost|fencing|Elasticsearch kNN|ann_elasticsearch|Elasticsearch vector indexing|Elasticsearch vector build|ERROR|WARN'
$deadline = $startedAt.AddSeconds($TimeoutSeconds)
$finished = $false
$jobResult = $null
Write-Host "Sending one question to $BaseUrl/api/chat" -ForegroundColor Cyan
Write-Host "Capturing new Backend log lines into $bundle"
Write-Host "Live progress is enabled; matching Backend log lines will appear below." -ForegroundColor Yellow
$lastProgressAt = Get-Date
try {
    while ((Get-Date) -lt $deadline) {
        foreach ($logPath in $logPaths) {
            if (-not (Test-Path -LiteralPath $logPath -PathType Leaf)) { continue }
            $stream=$null; $reader=$null
            try {
                $stream=[IO.File]::Open($logPath,[IO.FileMode]::Open,[IO.FileAccess]::Read,([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
                $offset=[int64]$offsets[$logPath]
                if ($stream.Length -lt $offset) { $offset=0 }
                [void]$stream.Seek($offset,[IO.SeekOrigin]::Begin)
                $reader=[IO.StreamReader]::new($stream,[Text.Encoding]::UTF8,$true,4096,$true)
                $newText=$reader.ReadToEnd()
                $offsets[$logPath]=$stream.Position
                foreach ($line in ($newText -split '[\r\n]+' | Where-Object { $_ -match $pattern })) {
                    if ($captured.Count -lt 10000) { $formatted = "[$([IO.Path]::GetFileName($logPath))] $line"; $captured.Add($formatted); Write-Host $formatted -ForegroundColor DarkGray }
                }
            } finally {
                if ($null -ne $reader) {$reader.Dispose()}
                if ($null -ne $stream) {$stream.Dispose()}
            }
        }
        if ($job.State -in @('Completed','Failed','Stopped')) {
            $finished=$true
            $jobResult=Receive-Job -Job $job -ErrorAction SilentlyContinue | Select-Object -Last 1
            break
        }
        if (((Get-Date) - $lastProgressAt).TotalSeconds -ge 10) {
            $elapsed = [math]::Round(((Get-Date) - $startedAt).TotalSeconds, 0)
            Write-Progress -Activity 'CRAI Chat request' -Status "Waiting for Backend: ${elapsed}s elapsed, $($captured.Count) matching log lines" -PercentComplete ($elapsed % 100)
            Write-Host "[CRAI] Still waiting: elapsed=${elapsed}s, captured_logs=$($captured.Count), job=$($job.State)" -ForegroundColor Cyan
            $lastProgressAt = Get-Date
        }
        Start-Sleep -Seconds $PollIntervalSeconds
    }
} finally {
    if (-not $finished -and $job.State -eq 'Running') { Stop-Job $job -ErrorAction SilentlyContinue }
    Remove-Job $job -Force -ErrorAction SilentlyContinue
}
# Capture the final bytes written between the last polling pass and HTTP completion.
foreach ($logPath in $logPaths) {
    if (-not (Test-Path -LiteralPath $logPath -PathType Leaf)) { continue }
    $stream=$null; $reader=$null
    try {
        $stream=[IO.File]::Open($logPath,[IO.FileMode]::Open,[IO.FileAccess]::Read,([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
        $offset=[int64]$offsets[$logPath]
        if ($stream.Length -lt $offset) { $offset=0 }
        [void]$stream.Seek($offset,[IO.SeekOrigin]::Begin)
        $reader=[IO.StreamReader]::new($stream,[Text.Encoding]::UTF8,$true,4096,$true)
        $newText=$reader.ReadToEnd()
        foreach ($line in ($newText -split '[\r\n]+' | Where-Object { $_ -match $pattern })) {
            if ($captured.Count -lt 10000) { $formatted = "[$([IO.Path]::GetFileName($logPath))] $line"; $captured.Add($formatted); Write-Host $formatted -ForegroundColor DarkGray }
        }
    } finally {
        if ($null -ne $reader) {$reader.Dispose()}
        if ($null -ne $stream) {$stream.Dispose()}
    }
}

$answer=$null; $requestError=$null; $parentId=$null; $httpStatusCode=$null; $httpStatusDescription=$null; $httpResponseBody=$null
if ($finished -and $null -ne $jobResult) {
    if ($jobResult.ok) { $answer=$jobResult.result; $parentId=$answer.crai_parent_execution_id }
    else {$requestError=$jobResult.error; $httpStatusCode=$jobResult.status_code; $httpStatusDescription=$jobResult.status_description; $httpResponseBody=$jobResult.response_body}
} elseif (-not $finished) {$requestError="Timed out after $TimeoutSeconds seconds; backend may still complete the request."}
else {$requestError='No response object returned from the chat job.'}

if ($null -ne $answer) {
    $answer | ConvertTo-Json -Depth 60 | Set-Content (Join-Path $bundle 'answer.json') -Encoding UTF8
    $text=$answer.choices[0].message.content
    if ($null -ne $text) {$text | Set-Content (Join-Path $bundle 'answer.txt') -Encoding UTF8}
}
$captured | Set-Content (Join-Path $bundle 'backend-matching-logs.txt') -Encoding UTF8
$ann=$null; $es=$null
try {$ann=Invoke-RestMethod "$BaseUrl/api/evaluation/ann/status" -TimeoutSec 15} catch {$ann=@{error=$_.Exception.Message}}
try {$es=Invoke-RestMethod "$BaseUrl/api/evaluation/ann/elasticsearch/status" -TimeoutSec 15} catch {$es=@{error=$_.Exception.Message}}
$ended=Get-Date
$report=[ordered]@{
    schema='crai-chat-diagnostics/v1'
    started_at=$startedAt.ToString('o')
    finished_at=$ended.ToString('o')
    elapsed_ms=[math]::Round(($ended-$startedAt).TotalMilliseconds,2)
    backend_url=$BaseUrl
    parent_execution_id=$parentId
    success=($null -ne $answer)
    error=$requestError
    http_status_code=$httpStatusCode
    http_status_description=$httpStatusDescription
    http_response_body=$httpResponseBody
    question=$Question
    ann_status=$ann
    elasticsearch_vector_status=$es
    captured_log_lines=$captured.Count
    note='Request sent to the same POST /api/chat endpoint used by CRAI Web; logs captured incrementally during execution.'
}
$report | ConvertTo-Json -Depth 30 | Set-Content (Join-Path $bundle 'diagnostics.json') -Encoding UTF8
@('CRAI Chat Diagnostics',"Started: $($startedAt.ToString('o'))","Finished: $($ended.ToString('o'))","Success: $($null -ne $answer)","Parent execution ID: $parentId","Error: $requestError","HTTP status: $httpStatusCode $httpStatusDescription","HTTP response body: $httpResponseBody","Captured log lines: $($captured.Count)",'','Files:',(Get-ChildItem $bundle -File | ForEach-Object {" - $($_.Name)"})) | Set-Content (Join-Path $bundle 'README.txt') -Encoding UTF8
Write-Progress -Activity 'CRAI Chat request' -Completed
if ($null -ne $answer) {Write-Host "Chat completed. Parent execution: $parentId" -ForegroundColor Green}
else {Write-Warning $requestError}
Write-Host "Diagnostics bundle: $bundle"
