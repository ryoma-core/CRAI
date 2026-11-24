param(
    [Parameter(Mandatory = $true)]
    [ValidateRange(1, 2147483647)]
    [int]$ProcessId,

    [ValidateRange(1, 60)]
    [int]$IntervalSeconds = 1,

    [ValidateRange(1, 86400)]
    [int]$DurationSeconds = 300,

    [Parameter(Mandatory = $true)]
    [string]$OutputPath
)

$ErrorActionPreference = "Stop"

$fullOutputPath = [System.IO.Path]::GetFullPath($OutputPath)
$outputDirectory = [System.IO.Path]::GetDirectoryName($fullOutputPath)
if (-not (Test-Path -LiteralPath $outputDirectory)) {
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
}
if (Test-Path -LiteralPath $fullOutputPath) {
    throw "Output file already exists; choose a new OutputPath: $fullOutputPath"
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

[StructLayout(LayoutKind.Sequential)]
public struct CraiProcessMemoryCountersEx {
    public uint cb;
    public uint PageFaultCount;
    public UIntPtr PeakWorkingSetSize;
    public UIntPtr WorkingSetSize;
    public UIntPtr QuotaPeakPagedPoolUsage;
    public UIntPtr QuotaPagedPoolUsage;
    public UIntPtr QuotaPeakNonPagedPoolUsage;
    public UIntPtr QuotaNonPagedPoolUsage;
    public UIntPtr PagefileUsage;
    public UIntPtr PeakPagefileUsage;
    public UIntPtr PrivateUsage;
}

public static class CraiProcessMemory {
    [DllImport("psapi.dll", SetLastError = true)]
    public static extern bool GetProcessMemoryInfo(
        IntPtr process,
        out CraiProcessMemoryCountersEx counters,
        uint size);
}
'@

$process = [System.Diagnostics.Process]::GetProcessById($ProcessId)
$stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
$firstSample = $true

Write-Host "Sampling PID $ProcessId ($($process.ProcessName)) every $IntervalSeconds second(s) for $DurationSeconds second(s)."
Write-Host "Output: $fullOutputPath"

while ($stopwatch.Elapsed.TotalSeconds -lt $DurationSeconds) {
    try {
        $process.Refresh()
        if ($process.HasExited) {
            Write-Warning "Process $ProcessId exited; stopping capture."
            break
        }

        $memoryCounters = New-Object CraiProcessMemoryCountersEx
        $memoryCounters.cb = [uint32][Runtime.InteropServices.Marshal]::SizeOf([type][CraiProcessMemoryCountersEx])
        if (-not [CraiProcessMemory]::GetProcessMemoryInfo($process.Handle, [ref]$memoryCounters, $memoryCounters.cb)) {
            throw "GetProcessMemoryInfo failed with Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error())"
        }

        $sample = [pscustomobject]@{
            TimestampUtc          = [DateTime]::UtcNow.ToString("o")
            ProcessId             = $process.Id
            ProcessName           = $process.ProcessName
            WorkingSetBytes       = $process.WorkingSet64
            PrivateBytes          = $process.PrivateMemorySize64
            PeakWorkingSetBytes   = [uint64]$memoryCounters.PeakWorkingSetSize.ToUInt64()
            PeakCommitBytes       = [uint64]$memoryCounters.PeakPagefileUsage.ToUInt64()
            PrivateCommitBytes    = [uint64]$memoryCounters.PrivateUsage.ToUInt64()
            VirtualBytes          = $process.VirtualMemorySize64
            PagedMemoryBytes      = $process.PagedMemorySize64
        }

        if ($firstSample) {
            $sample | Export-Csv -LiteralPath $fullOutputPath -NoTypeInformation -Encoding utf8
            $firstSample = $false
        }
        else {
            $sample | Export-Csv -LiteralPath $fullOutputPath -NoTypeInformation -Encoding utf8 -Append
        }
    }
    catch {
        Write-Warning "Sampling failed: $($_.Exception.Message)"
        break
    }

    Start-Sleep -Seconds $IntervalSeconds
}

$stopwatch.Stop()
if (-not $firstSample) {
    $rows = Import-Csv -LiteralPath $fullOutputPath
    $maxWorkingSet = ($rows | Measure-Object -Property WorkingSetBytes -Maximum).Maximum
    $maxPrivate = ($rows | Measure-Object -Property PrivateBytes -Maximum).Maximum
    $osPeakWorkingSet = ($rows | Measure-Object -Property PeakWorkingSetBytes -Maximum).Maximum
    $osPeakCommit = ($rows | Measure-Object -Property PeakCommitBytes -Maximum).Maximum
    $osPeakPrivateCommit = ($rows | Measure-Object -Property PrivateCommitBytes -Maximum).Maximum
    Write-Host "Samples: $($rows.Count)"
    Write-Host "Peak sampled Working Set: $maxWorkingSet bytes"
    Write-Host "Peak sampled Private Bytes: $maxPrivate bytes"
    Write-Host "OS-reported Peak Working Set: $osPeakWorkingSet bytes"
    Write-Host "OS-reported Peak Commit: $osPeakCommit bytes"
    Write-Host "OS-reported Peak Private Commit: $osPeakPrivateCommit bytes"
    Write-Host "Elapsed: $([math]::Round($stopwatch.Elapsed.TotalSeconds, 1)) seconds"
}
else {
    Write-Warning "No samples were recorded."
}
