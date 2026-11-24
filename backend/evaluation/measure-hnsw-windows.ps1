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

if (Test-Path -LiteralPath $OutputPath) {
    throw "Output file already exists; choose a new OutputPath: $OutputPath"
}

$process = [System.Diagnostics.Process]::GetProcessById($ProcessId)
$stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
$firstSample = $true

Write-Host "Sampling PID $ProcessId ($($process.ProcessName)) every $IntervalSeconds second(s) for $DurationSeconds second(s)."
Write-Host "Output: $((Resolve-Path -LiteralPath (Split-Path -Parent $OutputPath) -ErrorAction SilentlyContinue).Path)$([System.IO.Path]::GetFileName($OutputPath))"

while ($stopwatch.Elapsed.TotalSeconds -lt $DurationSeconds) {
    try {
        $process.Refresh()
        if ($process.HasExited) {
            Write-Warning "Process $ProcessId exited; stopping capture."
            break
        }

        $sample = [pscustomobject]@{
            TimestampUtc       = [DateTime]::UtcNow.ToString("o")
            ProcessId          = $process.Id
            ProcessName        = $process.ProcessName
            WorkingSetBytes    = $process.WorkingSet64
            PrivateBytes       = $process.PrivateMemorySize64
            VirtualBytes       = $process.VirtualMemorySize64
            PagedMemoryBytes   = $process.PagedMemorySize64
        }

        if ($firstSample) {
            $sample | Export-Csv -LiteralPath $OutputPath -NoTypeInformation -Encoding utf8
            $firstSample = $false
        }
        else {
            $sample | Export-Csv -LiteralPath $OutputPath -NoTypeInformation -Encoding utf8 -Append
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
    $rows = Import-Csv -LiteralPath $OutputPath
    $maxWorkingSet = ($rows | Measure-Object -Property WorkingSetBytes -Maximum).Maximum
    $maxPrivate = ($rows | Measure-Object -Property PrivateBytes -Maximum).Maximum
    Write-Host "Samples: $($rows.Count)"
    Write-Host "Peak Working Set: $maxWorkingSet bytes"
    Write-Host "Peak Private Bytes: $maxPrivate bytes"
    Write-Host "Elapsed: $([math]::Round($stopwatch.Elapsed.TotalSeconds, 1)) seconds"
}
else {
    Write-Warning "No samples were recorded."
}
