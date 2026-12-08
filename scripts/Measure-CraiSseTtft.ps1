[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$BaseUrl,
    [Parameter(Mandatory = $true)][string]$Model,
    [Parameter(Mandatory = $true)][string]$Prompt,
    [string]$ApiKey,
    [ValidateRange(1, 8192)][int]$MaxTokens = 128,
    [ValidateRange(1, 10)][int]$Repeat = 3,
    [string]$OutputPath
)
$ErrorActionPreference = "Stop"
function Get-FirstContentDelta {
    param([string]$Line)
    if (-not $Line.StartsWith("data:")) { return $null }
    $data = $Line.Substring(5).Trim()
    if ([string]::IsNullOrWhiteSpace($data) -or $data -eq "[DONE]") { return $null }
    try {
        $event = $data | ConvertFrom-Json -ErrorAction Stop
        $content = $event.choices[0].delta.content
        if ($content -is [string] -and $content.Length -gt 0) { return $content }
    } catch {}
    return $null
}
$uri = $BaseUrl.TrimEnd("/") + "/v1/chat/completions"
$results = @()
for ($iteration = 1; $iteration -le $Repeat; $iteration++) {
    $payload = @{
        model = $Model
        messages = @(@{ role = "user"; content = $Prompt })
        max_tokens = $MaxTokens
        stream = $true
    } | ConvertTo-Json -Depth 8 -Compress
    $request = [System.Net.HttpWebRequest]::Create($uri)
    $request.Method = "POST"
    $request.ContentType = "application/json"
    $request.Accept = "text/event-stream"
    $request.Timeout = 300000
    $request.ReadWriteTimeout = 300000
    if ($ApiKey) { $request.Headers["Authorization"] = "Bearer $ApiKey" }
    $bytes = [System.Text.Encoding]::UTF8.GetBytes($payload)
    $request.ContentLength = $bytes.Length
    $requestStream = $request.GetRequestStream()
    try { $requestStream.Write($bytes, 0, $bytes.Length) } finally { $requestStream.Dispose() }
    $started = [System.Diagnostics.Stopwatch]::StartNew()
    $firstTokenMs = $null
    $contentEvents = 0
    $response = $null
    $reader = $null
    try {
        $response = $request.GetResponse()
        $reader = New-Object System.IO.StreamReader($response.GetResponseStream(), [System.Text.Encoding]::UTF8)
        while (-not $reader.EndOfStream) {
            $line = $reader.ReadLine()
            if ($null -eq $line) { break }
            $delta = Get-FirstContentDelta -Line $line
            if ($null -ne $delta) {
                $contentEvents++
                if ($null -eq $firstTokenMs) { $firstTokenMs = $started.Elapsed.TotalMilliseconds }
            }
        }
    } catch [System.Net.WebException] {
        $details = $_.Exception.Message
        if ($_.Exception.Response) {
            $errorReader = New-Object System.IO.StreamReader($_.Exception.Response.GetResponseStream())
            try { $details = $errorReader.ReadToEnd() } finally { $errorReader.Dispose() }
        }
        throw "Streaming request failed: $details"
    } finally {
        $started.Stop()
        if ($reader) { $reader.Dispose() }
        if ($response) { $response.Dispose() }
    }
    $results += [pscustomobject]@{
        iteration = $iteration
        ttft_ms = $firstTokenMs
        stream_duration_ms = $started.Elapsed.TotalMilliseconds
        content_delta_events = $contentEvents
        first_content_observed = ($null -ne $firstTokenMs)
        measurement = "client_observed_first_nonempty_content_delta"
    }
}
$valid = @($results | Where-Object { $null -ne $_.ttft_ms } | ForEach-Object { [double]$_.ttft_ms } | Sort-Object)
$median = if ($valid.Count -gt 0) { $valid[[int][Math]::Floor(($valid.Count - 1) / 2)] } else { $null }
$summary = [pscustomobject]@{
    endpoint = $uri
    model = $Model
    repeat = $Repeat
    max_tokens = $MaxTokens
    results = $results
    ttft_ms_median = $median
    limitations = @(
        "Measures client-observed first non-empty SSE content delta, not GPU kernel token emission time.",
        "Run against the exact runtime URL/model/configuration used by CRAI.",
        "This harness does not change or instrument the CRAI Backend response route."
    )
}
$json = $summary | ConvertTo-Json -Depth 8
$json
if ($OutputPath) {
    $parent = Split-Path -Parent $OutputPath
    if ($parent -and -not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    Set-Content -LiteralPath $OutputPath -Value $json -Encoding UTF8
}
