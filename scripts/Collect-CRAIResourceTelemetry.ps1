[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$ProjectId,
    [string]$ApiBaseUrl = "http://127.0.0.1:8080",
    [ValidateRange(5,3600)][int]$IntervalSeconds = 15,
    [switch]$Once
)
$ErrorActionPreference = "Stop"
$controlToken = $env:CRAI_CONTROL_TOKEN
if ([string]::IsNullOrWhiteSpace($controlToken) -or $controlToken.Length -lt 32 -or $controlToken.Length -gt 256) { throw "Set CRAI_CONTROL_TOKEN to a 32-256 character control token." }
$controlToken = $env:CRAI_CONTROL_TOKEN
if ([string]::IsNullOrWhiteSpace($controlToken) -or $controlToken.Length -lt 32 -or $controlToken.Length -gt 256) {
    throw "CRAI_CONTROL_TOKEN must be set to a 32-256 character token."
}
function Get-ResourceSample {
    # CIM avoids localized Performance Counter path names on non-English Windows.
    $cpuSample = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'"
    if ($null -eq $cpuSample) { throw "Windows CPU telemetry is unavailable." }
    $cpu = [Math]::Max(0, [Math]::Min(100, [double]$cpuSample.PercentProcessorTime))
    $os = Get-CimInstance Win32_OperatingSystem
    $totalMb = [double]$os.TotalVisibleMemorySize / 1024.0
    $freeMb = [double]$os.FreePhysicalMemory / 1024.0
    if ($totalMb -le 0) { throw "Windows reported invalid physical memory capacity." }
    $memory = [Math]::Max(0, [Math]::Min(100, 100.0 * ($totalMb - $freeMb) / $totalMb))
    $gpuPercent = $null
    $nvidiaSmi = Get-Command nvidia-smi -ErrorAction SilentlyContinue
    if ($null -ne $nvidiaSmi) {
        try {
            $line = & $nvidiaSmi.Source --query-gpu=memory.used,memory.total --format=csv,noheader,nounits 2>$null | Select-Object -First 1
            if ($line -match '^\s*(\d+)\s*,\s*(\d+)\s*$' -and [double]$Matches[2] -gt 0) {
                $gpuPercent = [Math]::Round(100.0 * [double]$Matches[1] / [double]$Matches[2], 2)
            }
        } catch { $gpuPercent = $null }
    }
    return @{ cpu_percent=[Math]::Round($cpu,2); memory_percent=[Math]::Round($memory,2); free_memory_mb=[int][Math]::Floor($freeMb); gpu_memory_percent=$gpuPercent; source="windows-local-collector" }
}
$uri = "$($ApiBaseUrl.TrimEnd('/'))/api/projects/$ProjectId/resource-samples"
do {
    try {
        $sample = Get-ResourceSample
        $body = $sample | ConvertTo-Json -Compress
        $request = @{ Method="Post"; Uri=$uri; ContentType="application/json"; Headers=@{"x-crai-control-token"=$controlToken}; Body=$body; TimeoutSec=10 }
        $result = Invoke-RestMethod @request
        Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4} Result={5}" -f (Get-Date -Format o), $sample.cpu_percent, $sample.memory_percent, $sample.free_memory_mb, $sample.gpu_memory_percent, $result.recorded)
    } catch { Write-Warning "Resource telemetry submission failed: $($_.Exception.Message)" }
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
