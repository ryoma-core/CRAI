[CmdletBinding(SupportsShouldProcess=$true,ConfirmImpact='High')]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$QueriesFile,
    [string]$BackendBaseUrl='http://127.0.0.1:1869',
    [string]$Model,
    [ValidateRange(1,4)][int]$Concurrency=1,
    [ValidateRange(30,900)][int]$DurationSeconds=120,
    [ValidateRange(16,2048)][int]$MemoryPressureMiB=256,
    [ValidateRange(8,64)][int]$AllocationChunkMiB=8,
    [ValidateRange(1024,32768)][int]$MinimumAvailableMemoryMiB=4096,
    [ValidateRange(1,512)][int]$MaxTokens=48,
    [ValidateRange(50,100)][double]$MinimumSuccessRatePercent=95,
    [string]$ControlToken,
    [string]$OutputPath='.\artifacts\runtime-memory-pressure.json'
)

$ErrorActionPreference='Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
if (-not (Test-Path -LiteralPath $QueriesFile -PathType Leaf)) { throw "Queries file not found: $QueriesFile" }
$queries=@(Get-Content -LiteralPath $QueriesFile | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith('#') })
if ($queries.Count -eq 0) { throw 'QueriesFile must contain at least one non-empty prompt.' }
if ($AllocationChunkMiB -gt $MemoryPressureMiB) { throw 'AllocationChunkMiB cannot exceed MemoryPressureMiB.' }

$base=$BackendBaseUrl.TrimEnd('/')
$headers=@{Accept='application/json';'Content-Type'='application/json'}
if ($ControlToken) { $headers['x-crai-control-token']=$ControlToken }

function Get-MemorySnapshot {
    $os=Get-CimInstance -ClassName Win32_OperatingSystem
    [pscustomobject]@{
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        total_physical_mib=[Math]::Round(([double]$os.TotalVisibleMemorySize / 1024),2)
        available_physical_mib=[Math]::Round(([double]$os.FreePhysicalMemory / 1024),2)
    }
}
function Get-GpuSnapshot {
    $nvidia=Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if (-not $nvidia) { return $null }
    $rows=@(& $nvidia.Source '--query-gpu=index,uuid,memory.used,memory.free,memory.total,utilization.gpu' '--format=csv,noheader,nounits' 2>$null)
    if ($LASTEXITCODE -ne 0) { return $null }
    @($rows | ForEach-Object {
        $parts=$_ -split ',\s*'
        if ($parts.Count -ge 6) {
            [pscustomobject]@{index=$parts[0];uuid=$parts[1];used_mib=[int]$parts[2];free_mib=[int]$parts[3];total_mib=[int]$parts[4];utilization_percent=[int]$parts[5]}
        }
    })
}
function Get-Percentile([long[]]$Values,[double]$Percentile) {
    if ($Values.Count -eq 0) { return $null }
    $sorted=@($Values | Sort-Object)
    $index=[Math]::Ceiling($Percentile*$sorted.Count)-1
    return [long]$sorted[[Math]::Max(0,[Math]::Min($sorted.Count-1,$index))]
}

$initialMemory=Get-MemorySnapshot
$requiredFree=$MemoryPressureMiB+$MinimumAvailableMemoryMiB
if ($initialMemory.available_physical_mib -lt $requiredFree) {
    throw "Refusing memory pressure: available=$($initialMemory.available_physical_mib) MiB, requested=$MemoryPressureMiB MiB, required reserve=$MinimumAvailableMemoryMiB MiB."
}
if (-not $PSCmdlet.ShouldProcess("$MemoryPressureMiB MiB bounded host memory pressure against $base","Run CRAI runtime memory-pressure continuity test")) {
    return
}

$buffers=New-Object System.Collections.ArrayList
$requests=New-Object System.Collections.Generic.List[object]
$memorySamples=New-Object System.Collections.Generic.List[object]
$errors=New-Object System.Collections.Generic.List[string]
$latencies=New-Object System.Collections.Generic.List[long]
$started=(Get-Date).ToUniversalTime()
$watch=[Diagnostics.Stopwatch]::StartNew()
$allocatedMiB=0
$pressureReached=$false
$reserveMaintained=$true
$runtimeStatusReachable=$true
$gpuSamples=New-Object System.Collections.Generic.List[object]
$nextQuery=0
try {
    $chunkBytes=$AllocationChunkMiB*1MB
    while ($allocatedMiB -lt $MemoryPressureMiB) {
        $remaining=$MemoryPressureMiB-$allocatedMiB
        $thisChunk=[Math]::Min($AllocationChunkMiB,$remaining)
        $buffer=New-Object byte[] ($thisChunk*1MB)
        for ($offset=0; $offset -lt $buffer.Length; $offset+=4096) { $buffer[$offset]=1 }
        [void]$buffers.Add($buffer)
        $allocatedMiB+=$thisChunk
        $snapshot=Get-MemorySnapshot
        [void]$memorySamples.Add($snapshot)
        if ($snapshot.available_physical_mib -lt $MinimumAvailableMemoryMiB) {
            $reserveMaintained=$false
            throw "Memory reserve breached while allocating pressure: available=$($snapshot.available_physical_mib) MiB."
        }
    }
    $pressureReached=($allocatedMiB -eq $MemoryPressureMiB)
    $stopAt=[DateTime]::UtcNow.AddSeconds($DurationSeconds)
    Write-Host "Bounded host memory pressure active: $allocatedMiB MiB. Sending CRAI chat requests for $DurationSeconds seconds."

    while ([DateTime]::UtcNow -lt $stopAt) {
        $question=$queries[$nextQuery % $queries.Count]
        $nextQuery++
        $payload=@{
            messages=@(@{role='user';content=$question})
            stream=$false
            temperature=0
            seed=42
            max_tokens=$MaxTokens
        }
        if ($Model) { $payload.model=$Model }
        $requestWatch=[Diagnostics.Stopwatch]::StartNew()
        try {
            $response=Invoke-RestMethod -Method Post -Uri ($base+'/api/chat') -Headers $headers -Body ($payload | ConvertTo-Json -Depth 12) -TimeoutSec 180
            $requestWatch.Stop()
            $answer=[string]$response.choices[0].message.content
            $success=-not [string]::IsNullOrWhiteSpace($answer)
            $latencies.Add([long]$requestWatch.ElapsedMilliseconds)
            [void]$requests.Add([pscustomobject]@{
                sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
                success=$success
                latency_ms=$requestWatch.ElapsedMilliseconds
                model=[string]$response.model
                query_index=(($nextQuery-1) % $queries.Count)
                error=if($success){$null}else{'Empty assistant response'}
            })
        } catch {
            $requestWatch.Stop()
            [void]$requests.Add([pscustomobject]@{
                sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
                success=$false
                latency_ms=$requestWatch.ElapsedMilliseconds
                model=$null
                query_index=(($nextQuery-1) % $queries.Count)
                error=$_.Exception.Message
            })
            [void]$errors.Add($_.Exception.Message)
        }

        try {
            $runtime=Invoke-RestMethod -Method Get -Uri ($base+'/api/runtime/status') -Headers $headers -TimeoutSec 10
            if ($null -eq $runtime.runtime_profile) { throw 'runtime_profile missing from /api/runtime/status' }
        } catch {
            $runtimeStatusReachable=$false
            [void]$errors.Add("Runtime status: $($_.Exception.Message)")
        }
        $memory=Get-MemorySnapshot
        [void]$memorySamples.Add($memory)
        if ($memory.available_physical_mib -lt $MinimumAvailableMemoryMiB) {
            $reserveMaintained=$false
            throw "Minimum available memory reserve was breached: $($memory.available_physical_mib) MiB."
        }
        $gpu=Get-GpuSnapshot
        if ($null -ne $gpu) { [void]$gpuSamples.Add([pscustomobject]@{sampled_at_utc=$memory.sampled_at_utc;devices=$gpu}) }
        Start-Sleep -Seconds 1
    }

    $successes=@($requests | Where-Object { $_.success })
    $successRate=if($requests.Count){[Math]::Round(100*$successes.Count/$requests.Count,2)}else{0}
    $result=if(-not $pressureReached){'FAIL_PRESSURE_TARGET_NOT_REACHED'}elseif(-not $reserveMaintained){'FAIL_MEMORY_RESERVE_BREACHED'}elseif(-not $runtimeStatusReachable){'FAIL_RUNTIME_STATUS_UNREACHABLE'}elseif($requests.Count -lt 3){'FAIL_INSUFFICIENT_REQUESTS'}elseif($successRate -lt $MinimumSuccessRatePercent){'FAIL_REQUEST_CONTINUITY'}else{'PASS'}
    $report=[ordered]@{
        schema_version=1
        test='crai_runtime_bounded_memory_pressure_continuity'
        result=$result
        started_at_utc=$started.ToString('o')
        finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,2)
        backend_base_url=$base
        configured_duration_seconds=$DurationSeconds
        configured_concurrency=$Concurrency
        actual_concurrency=1
        requested_memory_pressure_mib=$MemoryPressureMiB
        allocated_memory_pressure_mib=$allocatedMiB
        allocation_chunk_mib=$AllocationChunkMiB
        minimum_available_memory_reserve_mib=$MinimumAvailableMemoryMiB
        initial_memory=$initialMemory
        minimum_observed_available_memory_mib=if($memorySamples.Count){[Math]::Round((@($memorySamples | ForEach-Object {$_.available_physical_mib} | Measure-Object -Minimum).Minimum),2)}else{$null}
        memory_reserve_maintained=$reserveMaintained
        runtime_status_reachable=$runtimeStatusReachable
        request_count=$requests.Count
        successful_requests=$successes.Count
        failed_requests=($requests.Count-$successes.Count)
        success_rate_percent=$successRate
        latency_ms=@{p50=(Get-Percentile $latencies.ToArray() 0.50);p95=(Get-Percentile $latencies.ToArray() 0.95);p99=(Get-Percentile $latencies.ToArray() 0.99)}
        gpu_telemetry_provider=if(Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue){'nvidia-smi'}else{'UNAVAILABLE'}
        gpu_samples=$gpuSamples.ToArray()
        memory_samples=$memorySamples.ToArray()
        requests=$requests.ToArray()
        errors=$errors.ToArray()
        limitations=@(
            'This test allocates bounded memory in the PowerShell controller process; it creates host-wide memory pressure but does not inject allocations into llama-server or prove the model process memory ceiling.',
            'The requested Concurrency parameter is retained for report compatibility; this implementation deliberately sends one request at a time to limit test-induced load.',
            'PASS means the Backend remained responsive and non-empty chat responses met the configured success threshold while the requested host memory allocation was held.',
            'This script does not stop, restart, kill, or reconfigure any CRAI runtime process.',
            'GPU telemetry is sampled at request boundaries and can miss short-lived peaks.'
        )
    }
    $full=[IO.Path]::GetFullPath($OutputPath)
    $parent=Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 16 | Set-Content -LiteralPath $full -Encoding UTF8
    $report | ConvertTo-Json -Depth 16
    if ($result -ne 'PASS') { throw "Runtime memory-pressure test failed: $result. Report: $full" }
    Write-Host "PASS: bounded host memory pressure continuity verified. Report: $full"
}
finally {
    $watch.Stop()
    $buffers.Clear()
    [GC]::Collect()
    [GC]::WaitForPendingFinalizers()
    [GC]::Collect()
}
