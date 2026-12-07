[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$QueriesFile,
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ModelId,
    [string]$RuntimeBaseUrl = 'http://127.0.0.1:8081',
    [ValidateRange(1,10000)][int]$Requests = 60,
    [ValidateRange(0,100)][int]$WarmupRequests = 3,
    [ValidateRange(1,8192)][int]$MaxTokens = 256,
    [ValidateRange(10,1800)][int]$RequestTimeoutSeconds = 300,
    [int]$RuntimeProcessId = 0,
    [string]$OutputPath = '.\artifacts\runtime-performance.json'
)
$ErrorActionPreference = 'Stop'
$QueriesFile = [IO.Path]::GetFullPath($QueriesFile)
if (-not (Test-Path -LiteralPath $QueriesFile -PathType Leaf)) { throw "Queries file not found: $QueriesFile" }
$queries = @(Get-Content -LiteralPath $QueriesFile | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
if ($queries.Count -eq 0) { throw 'Queries file must contain at least one non-empty query line.' }
$base = $RuntimeBaseUrl.TrimEnd('/')
$modelsUri = "$base/v1/models"
$chatUri = "$base/v1/chat/completions"

function ConvertTo-NullableInt([string]$Value) {
    $parsed = 0
    if ([int]::TryParse($Value.Trim(),[ref]$parsed)) { return $parsed }
    return $null
}
function Get-CraiGpuSnapshot {
    $nvidia = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if (-not $nvidia) { return $null }
    $gpuRows = @(& $nvidia.Source '--query-gpu=index,uuid,name,memory.used,memory.free,memory.total,utilization.gpu' '--format=csv,noheader,nounits' 2>$null)
    $gpus = @()
    foreach ($line in $gpuRows) {
        $parts = $line -split ',\s*'
        if ($parts.Count -lt 7) { continue }
        $gpus += [pscustomobject]@{
            index=$parts[0].Trim(); uuid=$parts[1].Trim(); name=$parts[2].Trim()
            memory_used_mib=(ConvertTo-NullableInt $parts[3]); memory_free_mib=(ConvertTo-NullableInt $parts[4])
            memory_total_mib=(ConvertTo-NullableInt $parts[5]); utilization_percent=(ConvertTo-NullableInt $parts[6])
        }
    }
    $processRows = @(& $nvidia.Source '--query-compute-apps=pid,process_name,used_memory' '--format=csv,noheader,nounits' 2>$null)
    $processes = @()
    foreach ($line in $processRows) {
        if ($line -match '^\s*(\d+)\s*,\s*(.*?)\s*,\s*(\d+|N/A)\s*$') {
            $memory = if ($Matches[3] -eq 'N/A') { $null } else { [int]$Matches[3] }
            $processes += [pscustomobject]@{pid=[int]$Matches[1];process_name=$Matches[2].Trim();used_memory_mib=$memory}
        }
    }
    return [ordered]@{devices=$gpus;compute_processes=$processes}
}
function Get-Percentile([double[]]$Values,[double]$Percentile) {
    if ($Values.Count -eq 0) { return $null }
    $sorted = @($Values | Sort-Object)
    $rank = [Math]::Max(1,[Math]::Ceiling($Percentile * $sorted.Count))
    return [Math]::Round([double]$sorted[$rank - 1],2)
}
function Invoke-CraiInference([string]$Query,[System.Net.Http.HttpClient]$Client) {
    $payload = @{
        model=$ModelId
        messages=@(@{role='user';content=$Query})
        temperature=0
        max_tokens=$MaxTokens
        stream=$false
    } | ConvertTo-Json -Depth 8 -Compress
    $content = [System.Net.Http.StringContent]::new($payload,[Text.Encoding]::UTF8,'application/json')
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $response = $null
    try {
        $response = $Client.PostAsync($chatUri,$content).GetAwaiter().GetResult()
        $bodyText = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        $watch.Stop()
        if (-not $response.IsSuccessStatusCode) {
            return [pscustomobject]@{success=$false;status_code=[int]$response.StatusCode;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2);prompt_tokens=$null;completion_tokens=$null;error=if($bodyText.Length -gt 2048){$bodyText.Substring(0,2048)}else{$bodyText}}
        }
        $body = $bodyText | ConvertFrom-Json
        return [pscustomobject]@{
            success=$true;status_code=[int]$response.StatusCode;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2)
            prompt_tokens=$body.usage.prompt_tokens;completion_tokens=$body.usage.completion_tokens;error=$null
        }
    } catch {
        $watch.Stop()
        return [pscustomobject]@{success=$false;status_code=$null;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2);prompt_tokens=$null;completion_tokens=$null;error=$_.Exception.Message}
    } finally {
        if ($response) { $response.Dispose() }
        $content.Dispose()
    }
}

$models = Invoke-RestMethod -Method Get -Uri $modelsUri -TimeoutSec 15
$modelIds = @($models.data | ForEach-Object {
    if ($_ -is [string]) { $_ }
    elseif ($_.PSObject.Properties['id']) { [string]$_.id }
})
if ($modelIds -notcontains $ModelId) { throw "Configured model '$ModelId' was not returned by $modelsUri. Discovered: $($modelIds -join ', ')" }

$handler = [System.Net.Http.HttpClientHandler]::new()
$client = [System.Net.Http.HttpClient]::new($handler)
$client.Timeout = [TimeSpan]::FromSeconds($RequestTimeoutSeconds)
$warmupResults = @()
$results = [Collections.Generic.List[object]]::new()
$gpuBefore = Get-CraiGpuSnapshot
$processBefore = if ($RuntimeProcessId -gt 0) { Get-Process -Id $RuntimeProcessId -ErrorAction SilentlyContinue } else { $null }
$wall = $null
try {
    for ($i=0; $i -lt $WarmupRequests; $i++) {
        $warmup = Invoke-CraiInference $queries[$i % $queries.Count] $client
        $warmupResults += $warmup
        if (-not $warmup.success) { Write-Warning "Warm-up request $($i+1) failed: $($warmup.error)" }
    }
    $wall = [Diagnostics.Stopwatch]::StartNew()
    for ($i=0; $i -lt $Requests; $i++) {
        $query = $queries[$i % $queries.Count]
        $gpu = Get-CraiGpuSnapshot
        $result = Invoke-CraiInference $query $client
        $gpuAfter = Get-CraiGpuSnapshot
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            $digest = $sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($query))
            $hash = [BitConverter]::ToString($digest).Replace('-','').ToLowerInvariant()
        } finally {
            $sha.Dispose()
        }
        $results.Add([pscustomobject]@{
            request_index=$i+1;query_sha256=$hash;success=$result.success;status_code=$result.status_code
            latency_ms=$result.latency_ms;prompt_tokens=$result.prompt_tokens;completion_tokens=$result.completion_tokens
            gpu_before=$gpu;gpu_after=$gpuAfter;error=$result.error
        })
        $label = if ($result.success) {'PASS'} else {'FAIL'}
        Write-Host ("[{0}/{1}] {2} {3:N1} ms" -f ($i+1),$Requests,$label,$result.latency_ms)
    }
} finally {
    if ($wall) { $wall.Stop() }
    $client.Dispose()
}
$gpuAfterRun = Get-CraiGpuSnapshot
$processAfter = if ($RuntimeProcessId -gt 0) { Get-Process -Id $RuntimeProcessId -ErrorAction SilentlyContinue } else { $null }
$successful = @($results | Where-Object success)
$failed = @($results | Where-Object { -not $_.success })
$latencies = [double[]]@($successful | ForEach-Object { $_.latency_ms })
$completionTokens = [double](@($successful | Where-Object { $_.completion_tokens -ne $null } | Measure-Object -Property completion_tokens -Sum).Sum)
$sumLatencySeconds = ($latencies | Measure-Object -Sum).Sum / 1000
$osCaption = try { (Get-CimInstance Win32_OperatingSystem -ErrorAction Stop).Caption } catch { [Environment]::OSVersion.VersionString }
$hardware = [ordered]@{
    computer=$env:COMPUTERNAME;os=$osCaption
    cpu=$env:PROCESSOR_IDENTIFIER;logical_processors=$env:NUMBER_OF_PROCESSORS
    runtime_process_id=if($RuntimeProcessId -gt 0){$RuntimeProcessId}else{$null}
    runtime_process_working_set_before_mib=if($processBefore){[Math]::Round($processBefore.WorkingSet64/1MB,1)}else{$null}
    runtime_process_working_set_after_mib=if($processAfter){[Math]::Round($processAfter.WorkingSet64/1MB,1)}else{$null}
}
try { $cs=Get-CimInstance Win32_ComputerSystem; $hardware.ram_total_mib=[Math]::Round($cs.TotalPhysicalMemory/1MB,0) } catch { $hardware.ram_total_mib=$null }
$report = [ordered]@{
    schema_version=1;generated_at_utc=(Get-Date).ToUniversalTime().ToString('o')
    runtime_endpoint=$base;model_id=$ModelId
    workload=[ordered]@{query_count=$queries.Count;requests=$Requests;warmup_requests=$WarmupRequests;max_tokens=$MaxTokens;concurrency=1;request_timeout_seconds=$RequestTimeoutSeconds}
    hardware=$hardware
    summary=[ordered]@{
        status=if($failed.Count -eq 0){'PASS'}else{'DEGRADED'}
        successful_requests=$successful.Count;failed_requests=$failed.Count
        error_rate=[Math]::Round($failed.Count/$Requests,4)
        wall_time_seconds=if($wall){[Math]::Round($wall.Elapsed.TotalSeconds,3)}else{0}
        throughput_requests_per_second=if($wall -and $wall.Elapsed.TotalSeconds -gt 0){[Math]::Round($successful.Count/$wall.Elapsed.TotalSeconds,3)}else{0}
        latency_ms=[ordered]@{
            p50=(Get-Percentile $latencies 0.50);p95=(Get-Percentile $latencies 0.95);p99=(Get-Percentile $latencies 0.99)
            min=if($latencies.Count){($latencies|Measure-Object -Minimum).Minimum}else{$null}
            max=if($latencies.Count){($latencies|Measure-Object -Maximum).Maximum}else{$null}
        }
        completion_tokens=$completionTokens
        completion_tokens_per_second=if($sumLatencySeconds -gt 0){[Math]::Round($completionTokens/$sumLatencySeconds,2)}else{$null}
    }
    gpu_before=$gpuBefore;gpu_after=$gpuAfterRun;requests=@($results)
    warmup_failures=@($warmupResults | Where-Object { -not $_.success })
    limitations=@(
        'This runner measures sequential single-client inference (concurrency=1), not queue saturation or multi-agent contention.',
        'GPU snapshots are sampled around each request; short-lived peaks between samples may be missed.',
        'Device-wide VRAM includes unrelated processes. Per-process compute memory is reported only when nvidia-smi exposes it.',
        'Configured KV-cache estimates are not substituted for runtime allocator telemetry.',
        'The benchmark records query hashes, not raw prompt text or generated response bodies.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) {[IO.Path]::GetFullPath($OutputPath)}else{[IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath))}
$directory = Split-Path -Parent $destination
if (-not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Runtime benchmark: $($report.summary.status)"
Write-Host "Requests: $($successful.Count) passed / $($failed.Count) failed"
Write-Host "Latency p50/p95/p99: $($report.summary.latency_ms.p50) / $($report.summary.latency_ms.p95) / $($report.summary.latency_ms.p99) ms"
Write-Host "Report: $destination"
if ($failed.Count -gt 0) { exit 2 }
