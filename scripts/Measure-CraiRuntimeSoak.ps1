[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$QueriesFile,
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ModelId,
    [string]$RuntimeBaseUrl = 'http://127.0.0.1:8081',
    [ValidateRange(1,16)][int]$Concurrency = 4,
    [ValidateRange(10,3600)][int]$DurationSeconds = 120,
    [ValidateRange(1,8192)][int]$MaxTokens = 128,
    [ValidateRange(10,1800)][int]$RequestTimeoutSeconds = 300,
    [int]$RuntimeProcessId = 0,
    [string]$ApiKey,
    [string]$OutputPath = '.\artifacts\runtime-soak.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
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
            index=$parts[0].Trim();uuid=$parts[1].Trim();name=$parts[2].Trim()
            memory_used_mib=(ConvertTo-NullableInt $parts[3]);memory_free_mib=(ConvertTo-NullableInt $parts[4])
            memory_total_mib=(ConvertTo-NullableInt $parts[5]);utilization_percent=(ConvertTo-NullableInt $parts[6])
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
    return [ordered]@{sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o');devices=$gpus;compute_processes=$processes}
}
function Get-Percentile([double[]]$Values,[double]$Percentile) {
    if ($Values.Count -eq 0) { return $null }
    $sorted = @($Values | Sort-Object)
    $rank = [Math]::Max(1,[Math]::Ceiling($Percentile * $sorted.Count))
    return [Math]::Round([double]$sorted[$rank - 1],2)
}
function Get-CraiHostSnapshot {
    $cpu = $null
    $memoryPercent = $null
    $freeMemoryMiB = $null
    $diskQueue = $null
    $diskLatencyMs = $null

    try {
        $processor = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'" -ErrorAction Stop
        if ($processor) { $cpu = [Math]::Round([double]$processor.PercentProcessorTime,2) }
    } catch {}

    try {
        $os = Get-CimInstance -ClassName Win32_OperatingSystem -ErrorAction Stop
        $totalMiB = [double]$os.TotalVisibleMemorySize / 1024
        $freeMemoryMiB = [Math]::Round(([double]$os.FreePhysicalMemory / 1024),1)
        if ($totalMiB -gt 0) {
            $memoryPercent = [Math]::Round((($totalMiB - $freeMemoryMiB) / $totalMiB) * 100,2)
        }
    } catch {}

    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk -ErrorAction Stop |
            Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($disk) {
            $diskQueue = [Math]::Round([double]$disk.CurrentDiskQueueLength,3)
            $diskLatencyMs = [Math]::Round(([double]$disk.AvgDisksecPerTransfer * 1000),3)
        }
    } catch {}

    $runtimeWorkingSetMiB = $null
    if ($RuntimeProcessId -gt 0) {
        try {
            $runtimeProcess = Get-Process -Id $RuntimeProcessId -ErrorAction Stop
            $runtimeWorkingSetMiB = [Math]::Round($runtimeProcess.WorkingSet64 / 1MB,1)
        } catch {}
    }

    return [pscustomobject]@{
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        cpu_percent=$cpu
        memory_percent=$memoryPercent
        free_memory_mib=$freeMemoryMiB
        disk_queue_length=$diskQueue
        disk_latency_ms=$diskLatencyMs
        runtime_process_working_set_mib=$runtimeWorkingSetMiB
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
if ($ApiKey) { $client.DefaultRequestHeaders.Authorization = [System.Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer',$ApiKey) }

$results = [System.Collections.Concurrent.ConcurrentBag[object]]::new()
$gpuSamples = [Collections.Generic.List[object]]::new()
$hostSamples = [Collections.Generic.List[object]]::new()
$pool = [RunspaceFactory]::CreateRunspacePool(1,$Concurrency)
$pool.Open()
$workerScript = {
    param($Uri,$Model,$PromptSet,$TokenLimit,$HttpClient,$StopAtUtc,$ResultBag,$Worker)
    $requestIndex = 0
    while ([DateTime]::UtcNow -lt $StopAtUtc) {
        $prompt = $PromptSet[($Worker + $requestIndex) % $PromptSet.Count]
        $payload = @{
            model=$Model
            messages=@(@{role='user';content=$prompt})
            temperature=0
            max_tokens=$TokenLimit
            stream=$false
        } | ConvertTo-Json -Depth 8 -Compress
        $content = [System.Net.Http.StringContent]::new($payload,[Text.Encoding]::UTF8,'application/json')
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $response = $null
        try {
            $response = $HttpClient.PostAsync($Uri,$content).GetAwaiter().GetResult()
            $bodyText = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
            $watch.Stop()
            if ($response.IsSuccessStatusCode) {
                $body = $bodyText | ConvertFrom-Json
                $ResultBag.Add([pscustomobject]@{
                    worker_id=$Worker;request_index=$requestIndex+1;success=$true
                    status_code=[int]$response.StatusCode;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2)
                    prompt_tokens=$body.usage.prompt_tokens;completion_tokens=$body.usage.completion_tokens;error=$null
                })
            } else {
                $errorText = if ($bodyText.Length -gt 1024) { $bodyText.Substring(0,1024) } else { $bodyText }
                $ResultBag.Add([pscustomobject]@{
                    worker_id=$Worker;request_index=$requestIndex+1;success=$false
                    status_code=[int]$response.StatusCode;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2)
                    prompt_tokens=$null;completion_tokens=$null;error=$errorText
                })
            }
        } catch {
            $watch.Stop()
            $ResultBag.Add([pscustomobject]@{
                worker_id=$Worker;request_index=$requestIndex+1;success=$false
                status_code=$null;latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2)
                prompt_tokens=$null;completion_tokens=$null;error=$_.Exception.Message
            })
        } finally {
            if ($response) { $response.Dispose() }
            $content.Dispose()
        }
        $requestIndex++
    }
}
$workers = [Collections.Generic.List[object]]::new()
$processBefore = if ($RuntimeProcessId -gt 0) { Get-Process -Id $RuntimeProcessId -ErrorAction SilentlyContinue } else { $null }
$gpuBefore = Get-CraiGpuSnapshot
$stopAt = [DateTime]::UtcNow.AddSeconds($DurationSeconds)
$wall = [Diagnostics.Stopwatch]::StartNew()
try {
    for ($worker=0; $worker -lt $Concurrency; $worker++) {
        $ps = [PowerShell]::Create()
        $ps.RunspacePool = $pool
        $null = $ps.AddScript($workerScript.ToString()).AddArgument($chatUri).AddArgument($ModelId).AddArgument($queries).AddArgument($MaxTokens).AddArgument($client).AddArgument($stopAt).AddArgument($results).AddArgument($worker)
        $handle = $ps.BeginInvoke()
        $workers.Add([pscustomobject]@{powershell=$ps;handle=$handle;worker_id=$worker})
    }

    $nextGpuSample = [DateTime]::UtcNow
    $nextHostSample = [DateTime]::UtcNow
    while (@($workers | Where-Object { -not $_.handle.IsCompleted }).Count -gt 0) {
        if ([DateTime]::UtcNow -ge $nextGpuSample) {
            $snapshot = Get-CraiGpuSnapshot
            if ($snapshot) { $gpuSamples.Add($snapshot) }
            $nextGpuSample = [DateTime]::UtcNow.AddSeconds(1)
        }
        if ([DateTime]::UtcNow -ge $nextHostSample) {
            $hostSamples.Add((Get-CraiHostSnapshot))
            $nextHostSample = [DateTime]::UtcNow.AddSeconds(2)
        }
        Start-Sleep -Milliseconds 200
    }
    foreach ($worker in $workers) {
        try { $null = $worker.powershell.EndInvoke($worker.handle) }
        catch { Write-Warning "Worker $($worker.worker_id) ended with an orchestration error: $($_.Exception.Message)" }
        finally { $worker.powershell.Dispose() }
    }
} finally {
    $wall.Stop()
    $pool.Close()
    $pool.Dispose()
    $client.Dispose()
}

$gpuAfter = Get-CraiGpuSnapshot
$processAfter = if ($RuntimeProcessId -gt 0) { Get-Process -Id $RuntimeProcessId -ErrorAction SilentlyContinue } else { $null }
$resultArray = @($results.ToArray())
$hostArray = @($hostSamples.ToArray())
$knownCpuSamples = @($hostArray | Where-Object { $null -ne $_.cpu_percent })
$knownMemorySamples = @($hostArray | Where-Object { $null -ne $_.memory_percent })
$knownFreeMemorySamples = @($hostArray | Where-Object { $null -ne $_.free_memory_mib })
$knownDiskQueueSamples = @($hostArray | Where-Object { $null -ne $_.disk_queue_length })
$knownDiskLatencySamples = @($hostArray | Where-Object { $null -ne $_.disk_latency_ms })
$hostPeak = [ordered]@{
    peak_cpu_percent=if($knownCpuSamples.Count){[Math]::Round((($knownCpuSamples | Measure-Object cpu_percent -Maximum).Maximum),2)}else{$null}
    peak_memory_percent=if($knownMemorySamples.Count){[Math]::Round((($knownMemorySamples | Measure-Object memory_percent -Maximum).Maximum),2)}else{$null}
    minimum_free_memory_mib=if($knownFreeMemorySamples.Count){[Math]::Round((($knownFreeMemorySamples | Measure-Object free_memory_mib -Minimum).Minimum),1)}else{$null}
    peak_disk_queue_length=if($knownDiskQueueSamples.Count){[Math]::Round((($knownDiskQueueSamples | Measure-Object disk_queue_length -Maximum).Maximum),3)}else{$null}
    peak_disk_latency_ms=if($knownDiskLatencySamples.Count){[Math]::Round((($knownDiskLatencySamples | Measure-Object disk_latency_ms -Maximum).Maximum),3)}else{$null}
}
$successful = @($resultArray | Where-Object success)
$failed = @($resultArray | Where-Object { -not $_.success })
$latencies = [double[]]@($successful | ForEach-Object { $_.latency_ms })
$completionTokens = [double](@($successful | Where-Object { $_.completion_tokens -ne $null } | Measure-Object -Property completion_tokens -Sum).Sum)
$sumLatencySeconds = ($latencies | Measure-Object -Sum).Sum / 1000
$gpuPeak = @()
$allSamples = @($gpuSamples.ToArray())
foreach ($group in @($allSamples | ForEach-Object { $_.devices } | ForEach-Object { $_ } | Where-Object { $_.uuid } | Group-Object uuid)) {
    $gpuPeak += [pscustomobject]@{
        uuid=$group.Name
        name=$group.Group[0].name
        peak_memory_used_mib=($group.Group | Measure-Object -Property memory_used_mib -Maximum).Maximum
        peak_utilization_percent=($group.Group | Measure-Object -Property utilization_percent -Maximum).Maximum
    }
}
$osCaption = try { (Get-CimInstance Win32_OperatingSystem -ErrorAction Stop).Caption } catch { [Environment]::OSVersion.VersionString }
$hardware = [ordered]@{
    computer=$env:COMPUTERNAME;os=$osCaption;cpu=$env:PROCESSOR_IDENTIFIER
    logical_processors=$env:NUMBER_OF_PROCESSORS
    runtime_process_id=if($RuntimeProcessId -gt 0){$RuntimeProcessId}else{$null}
    runtime_process_working_set_before_mib=if($processBefore){[Math]::Round($processBefore.WorkingSet64/1MB,1)}else{$null}
    runtime_process_working_set_after_mib=if($processAfter){[Math]::Round($processAfter.WorkingSet64/1MB,1)}else{$null}
}
try { $cs=Get-CimInstance Win32_ComputerSystem; $hardware.ram_total_mib=[Math]::Round($cs.TotalPhysicalMemory/1MB,0) } catch { $hardware.ram_total_mib=$null }
$report = [ordered]@{
    schema_version=1;generated_at_utc=(Get-Date).ToUniversalTime().ToString('o')
    runtime_endpoint=$base;model_id=$ModelId
    workload=[ordered]@{duration_seconds=$DurationSeconds;concurrency=$Concurrency;max_tokens=$MaxTokens;request_timeout_seconds=$RequestTimeoutSeconds;query_count=$queries.Count;completed_requests=$resultArray.Count}
    hardware=$hardware
    summary=[ordered]@{
        status=if($failed.Count -eq 0 -and $successful.Count -gt 0){'PASS'}else{'DEGRADED'}
        successful_requests=$successful.Count;failed_requests=$failed.Count
        error_rate=if($resultArray.Count){[Math]::Round($failed.Count/$resultArray.Count,4)}else{$null}
        wall_time_seconds=[Math]::Round($wall.Elapsed.TotalSeconds,3)
        throughput_requests_per_second=if($wall.Elapsed.TotalSeconds -gt 0){[Math]::Round($successful.Count/$wall.Elapsed.TotalSeconds,3)}else{0}
        latency_ms=[ordered]@{
            p50=(Get-Percentile $latencies 0.50);p95=(Get-Percentile $latencies 0.95);p99=(Get-Percentile $latencies 0.99)
            min=if($latencies.Count){($latencies|Measure-Object -Minimum).Minimum}else{$null}
            max=if($latencies.Count){($latencies|Measure-Object -Maximum).Maximum}else{$null}
        }
        completion_tokens=$completionTokens
        completion_tokens_per_second=if($wall.Elapsed.TotalSeconds -gt 0){[Math]::Round($completionTokens/$wall.Elapsed.TotalSeconds,2)}else{$null}
        aggregate_request_service_rate_tokens_per_second=if($sumLatencySeconds -gt 0){[Math]::Round($completionTokens/$sumLatencySeconds,2)}else{$null}
    }
    gpu_before=$gpuBefore;gpu_peak=$gpuPeak;gpu_samples=$allSamples;gpu_after=$gpuAfter
    host_peak=$hostPeak;host_samples=$hostArray
    requests=$resultArray
    limitations=@(
        'This is a direct llama.cpp-compatible endpoint load test; it does not prove CRAI Backend SQLite admission behavior.',
        'This run does not simulate primary/failover transitions. RuntimeManager failover tests remain a separate gate.',
        'GPU telemetry is sampled once per second and host telemetry every two seconds; shorter peaks may be missed.',
        'Device-wide VRAM includes unrelated processes; per-process memory is reported only when nvidia-smi exposes it.',
        'Host counters are OS-wide and are not exclusive CRAI process attribution.',
        'The report stores no raw prompts or generated response bodies.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) {[IO.Path]::GetFullPath($OutputPath)}else{[IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath))}
$directory = Split-Path -Parent $destination
if (-not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Runtime soak: $($report.summary.status)"
Write-Host "Concurrency: $Concurrency | Requests: $($successful.Count) passed / $($failed.Count) failed"
Write-Host "Latency p50/p95/p99: $($report.summary.latency_ms.p50) / $($report.summary.latency_ms.p95) / $($report.summary.latency_ms.p99) ms"
Write-Host "Report: $destination"
if ($failed.Count -gt 0 -or $successful.Count -eq 0) { exit 2 }
