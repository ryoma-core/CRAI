param(
    [int]$IntervalSeconds = 1,
    [string]$OutputRoot = "D:\CRAI-Bottleneck-Investigation"
)

$ErrorActionPreference = "SilentlyContinue"
New-Item -ItemType Directory -Force -Path $OutputRoot | Out-Null

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$csv = Join-Path $OutputRoot "chatgpt-browser-live-$stamp.csv"
$browserPattern = '^(chrome|msedge|firefox)$'

$nvidiaCommand = Get-Command "nvidia-smi.exe" -ErrorAction SilentlyContinue
$nvidiaPath = $null
if ($nvidiaCommand) {
    $nvidiaPath = $nvidiaCommand.Source
} else {
    $candidates = @(
        "$env:ProgramFiles\NVIDIA Corporation\NVSMI\nvidia-smi.exe",
        "${env:ProgramFiles(x86)}\NVIDIA Corporation\NVSMI\nvidia-smi.exe",
        "C:\Windows\System32\nvidia-smi.exe"
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) { $nvidiaPath = $candidate; break }
    }
}

$previousCpu = @{}
$previousSampleTime = Get-Date

Write-Host ""
Write-Host "ChatGPT Browser Resource Monitor" -ForegroundColor Cyan
Write-Host "CSV: $csv"
Write-Host "Browser processes: Chrome / Edge / Firefox"
Write-Host "Sampling interval: $IntervalSeconds second(s)"
Write-Host "Press Ctrl+C to stop." -ForegroundColor Yellow
Write-Host ""

while ($true) {
    $sampleStart = Get-Date
    $elapsed = ($sampleStart - $previousSampleTime).TotalSeconds
    if ($elapsed -le 0) { $elapsed = $IntervalSeconds }

    $cpuCounter = Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor |
        Where-Object { $_.Name -eq "_Total" } | Select-Object -First 1

    $os = Get-CimInstance Win32_OperatingSystem
    $ramTotalMB = [math]::Round(([double]$os.TotalVisibleMemorySize / 1024), 0)
    $ramFreeMB = [math]::Round(([double]$os.FreePhysicalMemory / 1024), 0)
    $ramUsedMB = $ramTotalMB - $ramFreeMB

    $browserProcesses = @(
        Get-Process -ErrorAction SilentlyContinue |
            Where-Object { $_.ProcessName -match $browserPattern }
    )

    $browserCpuPct = 0.0
    $browserWorkingSetMB = 0.0
    $browserPrivateMB = 0.0
    $browserThreads = 0
    $browserHandles = 0
    $currentIds = @{}

    foreach ($process in $browserProcesses) {
        $processId = [int]$process.Id
        $currentIds[$processId] = $true
        $cpuSeconds = 0.0
        if ($null -ne $process.CPU) { $cpuSeconds = [double]$process.CPU }

        if ($previousCpu.ContainsKey($processId)) {
            $cpuDelta = $cpuSeconds - [double]$previousCpu[$processId]
            if ($cpuDelta -ge 0) { $browserCpuPct += ($cpuDelta / $elapsed) * 100.0 }
        }
        $previousCpu[$processId] = $cpuSeconds
        $browserWorkingSetMB += ([double]$process.WorkingSet64 / 1MB)
        $browserPrivateMB += ([double]$process.PrivateMemorySize64 / 1MB)
        $browserThreads += $process.Threads.Count
        $browserHandles += $process.HandleCount
    }

    foreach ($oldId in @($previousCpu.Keys)) {
        if (-not $currentIds.ContainsKey([int]$oldId)) { $previousCpu.Remove($oldId) }
    }

    $gpuUtil = $null; $gpuMemoryUtil = $null; $vramUsedMB = $null
    $vramTotalMB = $null; $gpuPowerW = $null; $gpuTempC = $null; $gpuClockMHz = $null

    if ($nvidiaPath) {
        $gpuLine = & $nvidiaPath `
            --query-gpu=utilization.gpu,utilization.memory,memory.used,memory.total,power.draw,temperature.gpu,clocks.gr `
            --format=csv,noheader,nounits 2>$null | Select-Object -First 1

        if ($gpuLine) {
            $values = @($gpuLine -split ',')
            if ($values.Count -ge 7) {
                $parsed = @()
                foreach ($value in $values) {
                    $number = 0.0
                    if ([double]::TryParse(
                        $value.Trim(),
                        [Globalization.NumberStyles]::Float,
                        [Globalization.CultureInfo]::InvariantCulture,
                        [ref]$number
                    )) { $parsed += $number } else { $parsed += $null }
                }
                $gpuUtil = $parsed[0]; $gpuMemoryUtil = $parsed[1]
                $vramUsedMB = $parsed[2]; $vramTotalMB = $parsed[3]
                $gpuPowerW = $parsed[4]; $gpuTempC = $parsed[5]
                $gpuClockMHz = $parsed[6]
            }
        }
    }

    $diskReadMBps = $null; $diskWriteMBps = $null
    $disk = Get-CimInstance Win32_PerfFormattedData_PerfDisk_PhysicalDisk |
        Where-Object { $_.Name -eq "_Total" } | Select-Object -First 1
    if ($disk) {
        $diskReadMBps = [math]::Round(([double]$disk.DiskReadBytesPersec / 1MB), 2)
        $diskWriteMBps = [math]::Round(([double]$disk.DiskWriteBytesPersec / 1MB), 2)
    }

    $networkRxMBps = 0.0; $networkTxMBps = 0.0
    $networkCounters = @(
        Get-CimInstance Win32_PerfFormattedData_Tcpip_NetworkInterface |
            Where-Object { $_.Name -notmatch 'Loopback' }
    )
    foreach ($interface in $networkCounters) {
        $networkRxMBps += ([double]$interface.BytesReceivedPersec / 1MB)
        $networkTxMBps += ([double]$interface.BytesSentPersec / 1MB)
    }

    $row = [PSCustomObject]@{
        Timestamp = $sampleStart.ToString("yyyy-MM-dd HH:mm:ss.fff")
        SystemCPU_Pct = if ($cpuCounter) { [double]$cpuCounter.PercentProcessorTime } else { $null }
        BrowserCPU_Pct = [math]::Round($browserCpuPct, 2)
        RAM_Total_MB = $ramTotalMB
        RAM_Used_MB = $ramUsedMB
        RAM_Free_MB = $ramFreeMB
        Browser_ProcessCount = $browserProcesses.Count
        Browser_WorkingSet_MB = [math]::Round($browserWorkingSetMB, 2)
        Browser_Private_MB = [math]::Round($browserPrivateMB, 2)
        Browser_Threads = $browserThreads
        Browser_Handles = $browserHandles
        NVIDIA_GPU_Util_Pct = $gpuUtil
        NVIDIA_Mem_Util_Pct = $gpuMemoryUtil
        NVIDIA_VRAM_Used_MB = $vramUsedMB
        NVIDIA_VRAM_Total_MB = $vramTotalMB
        NVIDIA_Power_W = $gpuPowerW
        NVIDIA_Temp_C = $gpuTempC
        NVIDIA_Clock_MHz = $gpuClockMHz
        DiskRead_MBps = $diskReadMBps
        DiskWrite_MBps = $diskWriteMBps
        NetworkRx_MBps = [math]::Round($networkRxMBps, 3)
        NetworkTx_MBps = [math]::Round($networkTxMBps, 3)
    }

    $row | Export-Csv -Path $csv -NoTypeInformation -Append -Encoding UTF8
    $gpuText = if ($null -ne $gpuUtil) { "$gpuUtil%" } else { "N/A" }
    $vramText = if ($null -ne $vramUsedMB) { "$vramUsedMB/$vramTotalMB MB" } else { "N/A" }

    Write-Host (
        "{0} | CPU {1,5}% | Browser {2,7}% | RAM {3,6}/{4,6} MB | GPU {5,5} | VRAM {6} | Disk R/W {7}/{8} MB/s" -f
        $row.Timestamp, $row.SystemCPU_Pct, $row.BrowserCPU_Pct,
        $row.RAM_Used_MB, $row.RAM_Total_MB, $gpuText, $vramText,
        $row.DiskRead_MBps, $row.DiskWrite_MBps
    )

    $previousSampleTime = $sampleStart
    Start-Sleep -Seconds $IntervalSeconds
}
