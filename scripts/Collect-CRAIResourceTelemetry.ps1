[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ProjectId,
    [string]$ApiBaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(5,3600)][int]$IntervalSeconds = 15,
    [string[]]$ProcessNames = @('CRAI-Backend','llama-server','llama','blender'),
    [switch]$Once
)
$ErrorActionPreference = 'Stop'
$token = [Environment]::GetEnvironmentVariable('CRAI_CONTROL_TOKEN')
if ([string]::IsNullOrWhiteSpace($token) -or $token.Length -lt 32 -or $token.Length -gt 256) {
    throw 'CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
$headers = @{ 'x-crai-control-token'=$token }

function Get-CraiProcessTelemetry {
    param([string[]]$Names)
    $before = @(Get-Process -Name $Names -ErrorAction SilentlyContinue)
    $cpuBefore = ($before | Measure-Object -Property CPU -Sum).Sum
    if ($null -eq $cpuBefore) { $cpuBefore = 0.0 }
    Start-Sleep -Milliseconds 500
    $after = @(Get-Process -Name $Names -ErrorAction SilentlyContinue)
    $cpuAfter = ($after | Measure-Object -Property CPU -Sum).Sum
    if ($null -eq $cpuAfter) { $cpuAfter = $cpuBefore }
    $workingSet = ($after | Measure-Object -Property WorkingSet64 -Sum).Sum
    if ($null -eq $workingSet) { $workingSet = 0 }
    $cores = [Math]::Max(1,[Environment]::ProcessorCount)
    $cpu = [Math]::Max(0,(($cpuAfter-$cpuBefore)/0.5/$cores)*100)
    return @{
        process_cpu_percent=[Math]::Round($cpu,2)
        process_memory_mb=[int][Math]::Floor($workingSet/1MB)
        process_count=$after.Count
    }
}

function Get-CraiResourceSample {
    $processors = Get-CimInstance -ClassName Win32_Processor
    $cpuLoad = ($processors | Measure-Object -Property LoadPercentage -Average).Average
    $cpu = [Math]::Round([Math]::Max(0,[Math]::Min(100,[double]$cpuLoad)),2)

    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $totalMb = [double]$os.TotalVisibleMemorySize / 1024
    $freeMb = [double]$os.FreePhysicalMemory / 1024
    if ($totalMb -le 0) { throw 'Windows reported an invalid physical-memory total.' }
    $memory = [Math]::Round((($totalMb-$freeMb)/$totalMb)*100,2)

    $gpuMemoryPercent=$null; $gpuUtilization=$null; $gpuUsed=$null; $gpuTotal=$null
    $nvidia = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if ($nvidia) {
        $lines = @(& $nvidia.Source '--query-gpu=utilization.gpu,memory.used,memory.total' '--format=csv,noheader,nounits' 2>$null)
        $gpuRows = foreach ($line in $lines) {
            $parts = $line.Split(',')
            if ($parts.Count -eq 3 -and $parts[1].Trim() -match '^\d+
    }

    $diskRead=$null; $diskWrite=$null; $diskQueue=$null; $diskLatency=$null
    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
            Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($disk) {
            $diskRead=[Math]::Round(([double]$disk.DiskReadBytesPersec/1MB),3)
            $diskWrite=[Math]::Round(([double]$disk.DiskWriteBytesPersec/1MB),3)
            $diskQueue=[Math]::Round([double]$disk.CurrentDiskQueueLength,3)
            $diskLatency=[Math]::Round(([double]$disk.AvgDisksecPerTransfer*1000),3)
        }
    } catch { }

    $networkRx=$null; $networkTx=$null; $networkUtilization=$null
    try {
        $network = @(Get-CimInstance -ClassName Win32_PerfFormattedData_Tcpip_NetworkInterface |
            Where-Object { $_.Name -notmatch 'Loopback|isatap|Teredo' })
        if ($network.Count -gt 0) {
            $rxBytes=($network | Measure-Object -Property BytesReceivedPersec -Sum).Sum
            $txBytes=($network | Measure-Object -Property BytesSentPersec -Sum).Sum
            $bandwidth=($network | Measure-Object -Property CurrentBandwidth -Sum).Sum
            $networkRx=[Math]::Round(([double]$rxBytes/1MB),3)
            $networkTx=[Math]::Round(([double]$txBytes/1MB),3)
            if ($bandwidth -gt 0) {
                $networkUtilization=[Math]::Round(((8.0*([double]$rxBytes+[double]$txBytes)/[double]$bandwidth)*100),2)
                $networkUtilization=[Math]::Min(100,$networkUtilization)
            }
        }
    } catch { }

    $process = Get-CraiProcessTelemetry -Names $ProcessNames
    $llmInFlight=$null; $llmQueueDepth=$null; $llmLatencyMs=$null; $llmQueueWaitMs=$null; $llmLeaseDurationMs=$null
    try {
        $runtime = Invoke-RestMethod -Method Get -Uri ($ApiBaseUrl.TrimEnd('/')+'/api/runtime/status') -Headers $headers -TimeoutSec 3
        $admission=$runtime.runtime_profile.request_admission
        if ($null -ne $admission.active_requests) {
            $llmInFlight=[int]$admission.active_requests
        } elseif ($null -ne $admission.max_in_flight -and $null -ne $admission.available_slots) {
            $llmInFlight=[Math]::Max(0,[int]$admission.max_in_flight-[int]$admission.available_slots)
        }
        if ($null -ne $admission.queued_requests) { $llmQueueDepth=[int]$admission.queued_requests }
        if ($null -ne $admission.last_runtime_lease_duration_ms) { $llmLeaseDurationMs=[double]$admission.last_runtime_lease_duration_ms }
        if ($null -ne $admission.last_queue_wait_ms) { $llmQueueWaitMs=[double]$admission.last_queue_wait_ms }
    } catch { }

    return [ordered]@{
        cpu_percent=$cpu
        memory_percent=$memory
        free_memory_mb=[int][Math]::Floor($freeMb)
        gpu_memory_percent=$gpuMemoryPercent
        gpu_utilization_percent=$gpuUtilization
        gpu_memory_used_mb=$gpuUsed
        gpu_memory_total_mb=$gpuTotal
        disk_read_mb_s=$diskRead
        disk_write_mb_s=$diskWrite
        disk_queue_length=$diskQueue
        disk_latency_ms=$diskLatency
        network_rx_mb_s=$networkRx
        network_tx_mb_s=$networkTx
        network_utilization_percent=$networkUtilization
        process_cpu_percent=$process.process_cpu_percent
        process_memory_mb=$process.process_memory_mb
        llm_in_flight=$llmInFlight
        llm_queue_depth=$llmQueueDepth
        llm_request_latency_ms=$llmLatencyMs
        llm_queue_wait_ms=$llmQueueWaitMs
        llm_lease_duration_ms=$llmLeaseDurationMs
        source='windows-resource-intelligence-collector'
    }
}

do {
    $sample = Get-CraiResourceSample
    $uri = '{0}/api/projects/{1}/resource-samples' -f $ApiBaseUrl.TrimEnd('/'),[Uri]::EscapeDataString($ProjectId)
    $result = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType 'application/json' -Body ($sample | ConvertTo-Json -Depth 8 -Compress)
    $status = if ($result.diagnosis.status) { $result.diagnosis.status } else { 'unknown' }
    Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4}% VRAM={5}% DiskQ={6} Net={7}% Diagnosis={8}" -f
        (Get-Date -Format o),$sample.cpu_percent,$sample.memory_percent,$sample.free_memory_mb,
        $sample.gpu_utilization_percent,$sample.gpu_memory_percent,$sample.disk_queue_length,
        $sample.network_utilization_percent,$status)
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
 -and $parts[2].Trim() -match '^\d+
    }

    $diskRead=$null; $diskWrite=$null; $diskQueue=$null; $diskLatency=$null
    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
            Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($disk) {
            $diskRead=[Math]::Round(([double]$disk.DiskReadBytesPersec/1MB),3)
            $diskWrite=[Math]::Round(([double]$disk.DiskWriteBytesPersec/1MB),3)
            $diskQueue=[Math]::Round([double]$disk.CurrentDiskQueueLength,3)
            $diskLatency=[Math]::Round(([double]$disk.AvgDisksecPerTransfer*1000),3)
        }
    } catch { }

    $networkRx=$null; $networkTx=$null; $networkUtilization=$null
    try {
        $network = @(Get-CimInstance -ClassName Win32_PerfFormattedData_Tcpip_NetworkInterface |
            Where-Object { $_.Name -notmatch 'Loopback|isatap|Teredo' })
        if ($network.Count -gt 0) {
            $rxBytes=($network | Measure-Object -Property BytesReceivedPersec -Sum).Sum
            $txBytes=($network | Measure-Object -Property BytesSentPersec -Sum).Sum
            $bandwidth=($network | Measure-Object -Property CurrentBandwidth -Sum).Sum
            $networkRx=[Math]::Round(([double]$rxBytes/1MB),3)
            $networkTx=[Math]::Round(([double]$txBytes/1MB),3)
            if ($bandwidth -gt 0) {
                $networkUtilization=[Math]::Round(((8.0*([double]$rxBytes+[double]$txBytes)/[double]$bandwidth)*100),2)
                $networkUtilization=[Math]::Min(100,$networkUtilization)
            }
        }
    } catch { }

    $process = Get-CraiProcessTelemetry -Names $ProcessNames
    $llmInFlight=$null; $llmQueueDepth=$null; $llmLatencyMs=$null; $llmQueueWaitMs=$null; $llmLeaseDurationMs=$null
    try {
        $runtime = Invoke-RestMethod -Method Get -Uri ($ApiBaseUrl.TrimEnd('/')+'/api/runtime/status') -Headers $headers -TimeoutSec 3
        $admission=$runtime.runtime_profile.request_admission
        if ($null -ne $admission.active_requests) {
            $llmInFlight=[int]$admission.active_requests
        } elseif ($null -ne $admission.max_in_flight -and $null -ne $admission.available_slots) {
            $llmInFlight=[Math]::Max(0,[int]$admission.max_in_flight-[int]$admission.available_slots)
        }
        if ($null -ne $admission.queued_requests) { $llmQueueDepth=[int]$admission.queued_requests }
        if ($null -ne $admission.last_runtime_lease_duration_ms) { $llmLeaseDurationMs=[double]$admission.last_runtime_lease_duration_ms }
        if ($null -ne $admission.last_queue_wait_ms) { $llmQueueWaitMs=[double]$admission.last_queue_wait_ms }
    } catch { }

    return [ordered]@{
        cpu_percent=$cpu
        memory_percent=$memory
        free_memory_mb=[int][Math]::Floor($freeMb)
        gpu_memory_percent=$gpuMemoryPercent
        gpu_utilization_percent=$gpuUtilization
        gpu_memory_used_mb=$gpuUsed
        gpu_memory_total_mb=$gpuTotal
        disk_read_mb_s=$diskRead
        disk_write_mb_s=$diskWrite
        disk_queue_length=$diskQueue
        disk_latency_ms=$diskLatency
        network_rx_mb_s=$networkRx
        network_tx_mb_s=$networkTx
        network_utilization_percent=$networkUtilization
        process_cpu_percent=$process.process_cpu_percent
        process_memory_mb=$process.process_memory_mb
        llm_in_flight=$llmInFlight
        llm_queue_depth=$llmQueueDepth
        llm_request_latency_ms=$llmLatencyMs
        llm_queue_wait_ms=$llmQueueWaitMs
        llm_lease_duration_ms=$llmLeaseDurationMs
        source='windows-resource-intelligence-collector'
    }
}

do {
    $sample = Get-CraiResourceSample
    $uri = '{0}/api/projects/{1}/resource-samples' -f $ApiBaseUrl.TrimEnd('/'),[Uri]::EscapeDataString($ProjectId)
    $result = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType 'application/json' -Body ($sample | ConvertTo-Json -Depth 8 -Compress)
    $status = if ($result.diagnosis.status) { $result.diagnosis.status } else { 'unknown' }
    Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4}% VRAM={5}% DiskQ={6} Net={7}% Diagnosis={8}" -f
        (Get-Date -Format o),$sample.cpu_percent,$sample.memory_percent,$sample.free_memory_mb,
        $sample.gpu_utilization_percent,$sample.gpu_memory_percent,$sample.disk_queue_length,
        $sample.network_utilization_percent,$status)
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
) {
                $utilValue = $null
                if ($parts[0].Trim() -match '^\d+
    }

    $diskRead=$null; $diskWrite=$null; $diskQueue=$null; $diskLatency=$null
    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
            Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($disk) {
            $diskRead=[Math]::Round(([double]$disk.DiskReadBytesPersec/1MB),3)
            $diskWrite=[Math]::Round(([double]$disk.DiskWriteBytesPersec/1MB),3)
            $diskQueue=[Math]::Round([double]$disk.CurrentDiskQueueLength,3)
            $diskLatency=[Math]::Round(([double]$disk.AvgDisksecPerTransfer*1000),3)
        }
    } catch { }

    $networkRx=$null; $networkTx=$null; $networkUtilization=$null
    try {
        $network = @(Get-CimInstance -ClassName Win32_PerfFormattedData_Tcpip_NetworkInterface |
            Where-Object { $_.Name -notmatch 'Loopback|isatap|Teredo' })
        if ($network.Count -gt 0) {
            $rxBytes=($network | Measure-Object -Property BytesReceivedPersec -Sum).Sum
            $txBytes=($network | Measure-Object -Property BytesSentPersec -Sum).Sum
            $bandwidth=($network | Measure-Object -Property CurrentBandwidth -Sum).Sum
            $networkRx=[Math]::Round(([double]$rxBytes/1MB),3)
            $networkTx=[Math]::Round(([double]$txBytes/1MB),3)
            if ($bandwidth -gt 0) {
                $networkUtilization=[Math]::Round(((8.0*([double]$rxBytes+[double]$txBytes)/[double]$bandwidth)*100),2)
                $networkUtilization=[Math]::Min(100,$networkUtilization)
            }
        }
    } catch { }

    $process = Get-CraiProcessTelemetry -Names $ProcessNames
    $llmInFlight=$null; $llmQueueDepth=$null; $llmLatencyMs=$null; $llmQueueWaitMs=$null; $llmLeaseDurationMs=$null
    try {
        $runtime = Invoke-RestMethod -Method Get -Uri ($ApiBaseUrl.TrimEnd('/')+'/api/runtime/status') -Headers $headers -TimeoutSec 3
        $admission=$runtime.runtime_profile.request_admission
        if ($null -ne $admission.active_requests) {
            $llmInFlight=[int]$admission.active_requests
        } elseif ($null -ne $admission.max_in_flight -and $null -ne $admission.available_slots) {
            $llmInFlight=[Math]::Max(0,[int]$admission.max_in_flight-[int]$admission.available_slots)
        }
        if ($null -ne $admission.queued_requests) { $llmQueueDepth=[int]$admission.queued_requests }
        if ($null -ne $admission.last_runtime_lease_duration_ms) { $llmLeaseDurationMs=[double]$admission.last_runtime_lease_duration_ms }
        if ($null -ne $admission.last_queue_wait_ms) { $llmQueueWaitMs=[double]$admission.last_queue_wait_ms }
    } catch { }

    return [ordered]@{
        cpu_percent=$cpu
        memory_percent=$memory
        free_memory_mb=[int][Math]::Floor($freeMb)
        gpu_memory_percent=$gpuMemoryPercent
        gpu_utilization_percent=$gpuUtilization
        gpu_memory_used_mb=$gpuUsed
        gpu_memory_total_mb=$gpuTotal
        disk_read_mb_s=$diskRead
        disk_write_mb_s=$diskWrite
        disk_queue_length=$diskQueue
        disk_latency_ms=$diskLatency
        network_rx_mb_s=$networkRx
        network_tx_mb_s=$networkTx
        network_utilization_percent=$networkUtilization
        process_cpu_percent=$process.process_cpu_percent
        process_memory_mb=$process.process_memory_mb
        llm_in_flight=$llmInFlight
        llm_queue_depth=$llmQueueDepth
        llm_request_latency_ms=$llmLatencyMs
        llm_queue_wait_ms=$llmQueueWaitMs
        llm_lease_duration_ms=$llmLeaseDurationMs
        source='windows-resource-intelligence-collector'
    }
}

do {
    $sample = Get-CraiResourceSample
    $uri = '{0}/api/projects/{1}/resource-samples' -f $ApiBaseUrl.TrimEnd('/'),[Uri]::EscapeDataString($ProjectId)
    $result = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType 'application/json' -Body ($sample | ConvertTo-Json -Depth 8 -Compress)
    $status = if ($result.diagnosis.status) { $result.diagnosis.status } else { 'unknown' }
    Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4}% VRAM={5}% DiskQ={6} Net={7}% Diagnosis={8}" -f
        (Get-Date -Format o),$sample.cpu_percent,$sample.memory_percent,$sample.free_memory_mb,
        $sample.gpu_utilization_percent,$sample.gpu_memory_percent,$sample.disk_queue_length,
        $sample.network_utilization_percent,$status)
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
) { $utilValue = [double]$parts[0].Trim() }
                [pscustomobject]@{ utilization=$utilValue; used=[double]$parts[1].Trim(); total=[double]$parts[2].Trim() }
            }
        }
        if (@($gpuRows).Count -gt 0) {
            $knownUtil = @($gpuRows | Where-Object { $null -ne $_.utilization })
            if ($knownUtil.Count -gt 0) { $gpuUtilization=[double](($knownUtil | Measure-Object utilization -Maximum).Maximum) }
            $gpuUsed=[int][Math]::Floor(($gpuRows | Measure-Object used -Sum).Sum)
            $gpuTotal=[int][Math]::Floor(($gpuRows | Measure-Object total -Sum).Sum)
            if ($gpuTotal -gt 0) { $gpuMemoryPercent=[Math]::Round(($gpuUsed/$gpuTotal)*100,2) }
        }
    }

    $diskRead=$null; $diskWrite=$null; $diskQueue=$null; $diskLatency=$null
    try {
        $disk = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
            Where-Object { $_.Name -eq '_Total' } | Select-Object -First 1
        if ($disk) {
            $diskRead=[Math]::Round(([double]$disk.DiskReadBytesPersec/1MB),3)
            $diskWrite=[Math]::Round(([double]$disk.DiskWriteBytesPersec/1MB),3)
            $diskQueue=[Math]::Round([double]$disk.CurrentDiskQueueLength,3)
            $diskLatency=[Math]::Round(([double]$disk.AvgDisksecPerTransfer*1000),3)
        }
    } catch { }

    $networkRx=$null; $networkTx=$null; $networkUtilization=$null
    try {
        $network = @(Get-CimInstance -ClassName Win32_PerfFormattedData_Tcpip_NetworkInterface |
            Where-Object { $_.Name -notmatch 'Loopback|isatap|Teredo' })
        if ($network.Count -gt 0) {
            $rxBytes=($network | Measure-Object -Property BytesReceivedPersec -Sum).Sum
            $txBytes=($network | Measure-Object -Property BytesSentPersec -Sum).Sum
            $bandwidth=($network | Measure-Object -Property CurrentBandwidth -Sum).Sum
            $networkRx=[Math]::Round(([double]$rxBytes/1MB),3)
            $networkTx=[Math]::Round(([double]$txBytes/1MB),3)
            if ($bandwidth -gt 0) {
                $networkUtilization=[Math]::Round(((8.0*([double]$rxBytes+[double]$txBytes)/[double]$bandwidth)*100),2)
                $networkUtilization=[Math]::Min(100,$networkUtilization)
            }
        }
    } catch { }

    $process = Get-CraiProcessTelemetry -Names $ProcessNames
    $llmInFlight=$null; $llmQueueDepth=$null; $llmLatencyMs=$null; $llmQueueWaitMs=$null; $llmLeaseDurationMs=$null
    try {
        $runtime = Invoke-RestMethod -Method Get -Uri ($ApiBaseUrl.TrimEnd('/')+'/api/runtime/status') -Headers $headers -TimeoutSec 3
        $admission=$runtime.runtime_profile.request_admission
        if ($null -ne $admission.active_requests) {
            $llmInFlight=[int]$admission.active_requests
        } elseif ($null -ne $admission.max_in_flight -and $null -ne $admission.available_slots) {
            $llmInFlight=[Math]::Max(0,[int]$admission.max_in_flight-[int]$admission.available_slots)
        }
        if ($null -ne $admission.queued_requests) { $llmQueueDepth=[int]$admission.queued_requests }
        if ($null -ne $admission.last_runtime_lease_duration_ms) { $llmLeaseDurationMs=[double]$admission.last_runtime_lease_duration_ms }
        if ($null -ne $admission.last_queue_wait_ms) { $llmQueueWaitMs=[double]$admission.last_queue_wait_ms }
    } catch { }

    return [ordered]@{
        cpu_percent=$cpu
        memory_percent=$memory
        free_memory_mb=[int][Math]::Floor($freeMb)
        gpu_memory_percent=$gpuMemoryPercent
        gpu_utilization_percent=$gpuUtilization
        gpu_memory_used_mb=$gpuUsed
        gpu_memory_total_mb=$gpuTotal
        disk_read_mb_s=$diskRead
        disk_write_mb_s=$diskWrite
        disk_queue_length=$diskQueue
        disk_latency_ms=$diskLatency
        network_rx_mb_s=$networkRx
        network_tx_mb_s=$networkTx
        network_utilization_percent=$networkUtilization
        process_cpu_percent=$process.process_cpu_percent
        process_memory_mb=$process.process_memory_mb
        llm_in_flight=$llmInFlight
        llm_queue_depth=$llmQueueDepth
        llm_request_latency_ms=$llmLatencyMs
        llm_queue_wait_ms=$llmQueueWaitMs
        llm_lease_duration_ms=$llmLeaseDurationMs
        source='windows-resource-intelligence-collector'
    }
}

do {
    $sample = Get-CraiResourceSample
    $uri = '{0}/api/projects/{1}/resource-samples' -f $ApiBaseUrl.TrimEnd('/'),[Uri]::EscapeDataString($ProjectId)
    $result = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType 'application/json' -Body ($sample | ConvertTo-Json -Depth 8 -Compress)
    $status = if ($result.diagnosis.status) { $result.diagnosis.status } else { 'unknown' }
    Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4}% VRAM={5}% DiskQ={6} Net={7}% Diagnosis={8}" -f
        (Get-Date -Format o),$sample.cpu_percent,$sample.memory_percent,$sample.free_memory_mb,
        $sample.gpu_utilization_percent,$sample.gpu_memory_percent,$sample.disk_queue_length,
        $sample.network_utilization_percent,$status)
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
