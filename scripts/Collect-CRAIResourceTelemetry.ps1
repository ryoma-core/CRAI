[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$ProjectId,
    [string]$ApiBaseUrl = "http://127.0.0.1:8080",
    [ValidateRange(5,3600)][int]$IntervalSeconds = 15,
    [switch]$Once
)
$ErrorActionPreference = "Stop"
$token = $env:CRAI_API_TOKEN
if ([string]::IsNullOrWhiteSpace($token)) { throw "Set CRAI_API_TOKEN to a project-authorized API token." }
function Get-ResourceSample {
    $cpuSamples = Get-Counter '\Processor(_Total)\% Processor Time' -SampleInterval 1 -MaxSamples 2
    $cpu = [Math]::Max(0, [Math]::Min(100, [double]$cpuSamples.CounterSamples[-1].CookedValue))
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
$headers = @{ Authorization = "Bearer $token" }
$uri = "$($ApiBaseUrl.TrimEnd('/'))/api/projects/$ProjectId/resource-samples"
do {
    try {
        $sample = Get-ResourceSample
        $body = $sample | ConvertTo-Json -Compress
        $request = @{ Method="Post"; Uri=$uri; Headers=$headers; ContentType="application/json"; Body=$body; TimeoutSec=10 }
        $result = Invoke-RestMethod @request
        Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4} Result={5}" -f (Get-Date -Format o), $sample.cpu_percent, $sample.memory_percent, $sample.free_memory_mb, $sample.gpu_memory_percent, $result.recorded)
    } catch { Write-Warning "Resource telemetry submission failed: $($_.Exception.Message)" }
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
