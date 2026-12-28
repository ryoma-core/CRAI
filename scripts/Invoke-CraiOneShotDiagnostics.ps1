[CmdletBinding()]
param(
    [ValidateRange(15,900)][int]$DurationSeconds = 120,
    [ValidateRange(1,10)][int]$SampleIntervalSeconds = 1,
    [string]$BackendUrl = 'http://127.0.0.1:8080',
    [string]$GenerationRuntimeUrl = 'http://127.0.0.1:8081',
    [string]$EmbeddingRuntimeUrl = 'http://127.0.0.1:8082',
    [string]$OutputPath = '.\artifacts\crai-one-shot-diagnostics.json',
    [int]$LogTailLines = 250
)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }

function Get-EndpointSnapshot([string]$Name, [string]$Url) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try {
        $response = Invoke-WebRequest -Uri $Url -Method Get -TimeoutSec 2 -UseBasicParsing
        $watch.Stop()
        return [pscustomobject]@{ name=$Name; url=$Url; reachable=$true; status_code=[int]$response.StatusCode; latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2); error=$null }
    } catch {
        $watch.Stop()
        $status = $null
        if ($_.Exception.Response) { try { $status = [int]$_.Exception.Response.StatusCode } catch {} }
        return [pscustomobject]@{ name=$Name; url=$Url; reachable=$false; status_code=$status; latency_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2); error=$_.Exception.Message }
    }
}
function Get-ProcessSnapshot {
    $names = @('crai-backend','node','llama-server','java','elasticsearch')
    $items = @()
    foreach ($name in $names) {
        foreach ($p in @(Get-Process -Name $name -ErrorAction SilentlyContinue)) {
            $cpu = $null
            try { $cpu = [Math]::Round($p.CPU,3) } catch {}
            $items += [pscustomobject]@{
                name=$p.ProcessName; pid=$p.Id; cpu_seconds=$cpu
                working_set_mib=[Math]::Round($p.WorkingSet64/1MB,1)
                private_memory_mib=[Math]::Round($p.PrivateMemorySize64/1MB,1)
                threads=$p.Threads.Count; handles=$p.HandleCount
            }
        }
    }
    return $items
}
function Get-GpuSnapshot {
    $cmd = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if (-not $cmd) { return $null }
    $rows = @(& $cmd.Source '--query-gpu=index,name,utilization.gpu,memory.used,memory.free,memory.total,temperature.gpu,power.draw' '--format=csv,noheader,nounits' 2>$null)
    if ($LASTEXITCODE -ne 0) { return $null }
    return @($rows | ForEach-Object {
        $v = $_ -split ',\s*'
        if ($v.Count -ge 8) {
            [pscustomobject]@{ index=$v[0]; name=$v[1]; utilization_percent=$v[2]; memory_used_mib=$v[3]; memory_free_mib=$v[4]; memory_total_mib=$v[5]; temperature_c=$v[6]; power_w=$v[7] }
        }
    })
}
function Get-LogTail([string]$Path, [int]$Count) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        $info = Get-Item -LiteralPath $Path
        return [pscustomobject]@{ path=$Path; length_bytes=$info.Length; last_write_time_utc=$info.LastWriteTimeUtc.ToString('o'); tail=@(Get-Content -LiteralPath $Path -Tail $Count -ErrorAction Stop) }
    } catch {
        return [pscustomobject]@{ path=$Path; error=$_.Exception.Message; tail=@() }
    }
}

$homePath = if ($env:CRAI_HOME) { $env:CRAI_HOME } else { 'D:\RYOMA-AI' }
$runtimePath = Join-Path $homePath 'runtime'
$logNames = @('crai-backend.log','crai-backend-error.log','crai-web.log','crai-web-error.log','crai-server.log','crai-server-error.log')
$logPaths = @($logNames | ForEach-Object { Join-Path $runtimePath $_ })
$started = (Get-Date).ToUniversalTime()
$osCaption = try { (Get-CimInstance Win32_OperatingSystem -ErrorAction Stop).Caption } catch { [Environment]::OSVersion.VersionString }
$hardware = [ordered]@{
    computer_name=$env:COMPUTERNAME
    os=$osCaption
    cpu=$env:PROCESSOR_IDENTIFIER
    logical_processors=$env:NUMBER_OF_PROCESSORS
    powershell_version=$PSVersionTable.PSVersion.ToString()
}
try { $cs=Get-CimInstance Win32_ComputerSystem; $hardware.ram_total_mib=[Math]::Round($cs.TotalPhysicalMemory/1MB,0) } catch { $hardware.ram_total_mib=$null }

Write-Host ''
Write-Host 'CRAI one-shot diagnostic capture' -ForegroundColor Cyan
Write-Host "Duration: $DurationSeconds seconds. Start your normal CRAI usage now."
Write-Host 'Do not run benchmarks or change service configuration during this capture.'
Write-Host 'Prompt text and generated answers are NOT intentionally collected.'
Write-Host 'Progress is printed every 10 seconds; endpoint probes have a 2-second timeout.'
Write-Host ''

$initialEndpoints = @(
    Get-EndpointSnapshot 'backend_health' ($BackendUrl.TrimEnd('/')+'/health')
    Get-EndpointSnapshot 'backend_ready' ($BackendUrl.TrimEnd('/')+'/ready')
    Get-EndpointSnapshot 'generation_props' ($GenerationRuntimeUrl.TrimEnd('/')+'/props')
    Get-EndpointSnapshot 'embedding_models' ($EmbeddingRuntimeUrl.TrimEnd('/')+'/v1/models')
)
$samples = [Collections.Generic.List[object]]::new()
$watch = [Diagnostics.Stopwatch]::StartNew()
$lastProgress = 0
while ($watch.Elapsed.TotalSeconds -lt $DurationSeconds) {
    $sampleTime = (Get-Date).ToUniversalTime().ToString('o')
    $samples.Add([pscustomobject]@{
        sampled_at_utc=$sampleTime
        processes=(Get-ProcessSnapshot)
        gpu=(Get-GpuSnapshot)
        backend_health=(Get-EndpointSnapshot 'backend_health' ($BackendUrl.TrimEnd('/')+'/health'))
        generation_props=(Get-EndpointSnapshot 'generation_props' ($GenerationRuntimeUrl.TrimEnd('/')+'/props'))
    })
    $elapsed = [int]$watch.Elapsed.TotalSeconds
    if (($elapsed - $lastProgress) -ge 10) {
        Write-Host ("Capture progress: {0}/{1}s, samples={2}" -f [Math]::Min($elapsed,$DurationSeconds),$DurationSeconds,$samples.Count)
        $lastProgress = $elapsed
    }
    $remaining = $DurationSeconds - $elapsed
    if ($remaining -gt 0) { Start-Sleep -Seconds ([Math]::Min($SampleIntervalSeconds,$remaining)) }
}
$watch.Stop()
$finished = (Get-Date).ToUniversalTime()
$logs = @($logPaths | ForEach-Object { Get-LogTail $_ $LogTailLines } | Where-Object { $_ -ne $null })
$report = [ordered]@{
    schema_version=1
    diagnostic_type='crai_one_shot_runtime_and_service_capture'
    started_at_utc=$started.ToString('o')
    finished_at_utc=$finished.ToString('o')
    duration_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,2)
    sample_interval_seconds=$SampleIntervalSeconds
    hardware=$hardware
    endpoints_at_start=$initialEndpoints
    sample_count=$samples.Count
    samples=$samples.ToArray()
    logs=$logs
    interpretation_limits=@(
        'This capture measures process-level CPU time, memory, thread and handle counts, GPU snapshots, and endpoint reachability/latency.',
        'It does not identify individual Rust function timings, SQL query timings, React component render costs, or browser long tasks.',
        'Backend and frontend log tails may contain operational details. Review and redact secrets, tokens, local paths, and personal data before sharing.',
        'GPU snapshots are periodic and can miss short-lived peaks. Device memory may include other processes.',
        'No prompt or generated answer body is intentionally recorded by this collector.'
    )
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
$parent = Split-Path -Parent $destination
if ($parent -and -not (Test-Path -LiteralPath $parent)) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host ''
Write-Host 'Capture complete.' -ForegroundColor Green
Write-Host "Samples: $($samples.Count)"
Write-Host "Log files included: $($logs.Count)"
Write-Host "Report: $destination"
Write-Host 'Review the log sections for secrets or personal data before sharing the report.'
